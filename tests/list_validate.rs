//! List-level `validate` (the serializer's `validate_list` slot, DRF
//! `ListSerializer` semantics) sees one mutation's complete write set after
//! per-row slots and before persistence. Rejections roll back; amendments
//! are persisted. Cross-row rules are authored on the entity's serializer —
//! the only public declaration surface since CDN-4.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use common::{probes, write_rows};
use sea_orm::{ActiveValue, ConnectionTrait, DatabaseTransaction, EntityTrait, Schema, Set, Value};
use seaography::{Builder, BuilderContext};
use seaolim::{
    register_hooked_create_one, register_hooked_delete, register_hooked_update, Serializer,
    ViewSerializers, WriteSetEntry,
};

static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(BuilderContext::default);

async fn schema_with<S>(serializer: S) -> seaography::async_graphql::dynamic::Schema
where
    S: Serializer<write_rows::ActiveModel> + Clone + 'static,
{
    let database = common::database_with_write_rows().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_hooked_create_one::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        registered(serializer.clone()),
    );
    register_hooked_update::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        registered(serializer.clone()),
    );
    register_hooked_delete::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        registered(serializer),
    );
    builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build list-validate schema")
}

async fn schema_with_two_entities<S>(serializer: S) -> seaography::async_graphql::dynamic::Schema
where
    S: Serializer<write_rows::ActiveModel> + Clone + 'static,
{
    let database = common::database_with_write_rows().await;
    let create =
        Schema::new(database.get_database_backend()).create_table_from_entity(probes::Entity);
    database
        .execute(&create)
        .await
        .expect("create probes table");
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        registered(serializer),
    );
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        ViewSerializers::default(),
    );
    builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build two-entity list-validate schema")
}

fn active_value<T: Clone + Into<Value>>(value: &ActiveValue<T>) -> Option<T> {
    match value {
        ActiveValue::Set(value) | ActiveValue::Unchanged(value) => Some(value.clone()),
        ActiveValue::NotSet => None,
    }
}

/// The cross-row rule: at most one active row per parent, judged over the
/// database state as this write set would leave it.
#[derive(Clone)]
struct OneActivePerParent;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for OneActivePerParent {
    async fn validate_list(
        &self,
        transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        let current = write_rows::Entity::find()
            .all(transaction)
            .await
            .map_err(|error| error.to_string())?;
        let mut proposed: HashMap<i64, (i64, bool)> = current
            .into_iter()
            .map(|row| (row.id, (row.parent_id, row.active)))
            .collect();
        let mut next_create_id = -1;

        for entry in write_set.iter_mut() {
            if let WriteSetEntry::Delete { old_row, .. } = entry {
                proposed.remove(&old_row.id);
                continue;
            }
            let old_id = entry.old_row().map(|old| old.id);
            let active = entry.row_mut();
            let (Some(parent_id), Some(is_active)) = (
                active_value(&active.parent_id),
                active_value(&active.active),
            ) else {
                continue;
            };
            let id = old_id.unwrap_or_else(|| {
                let id = next_create_id;
                next_create_id -= 1;
                id
            });
            proposed.insert(id, (parent_id, is_active));
        }

        let mut active_by_parent: HashMap<i64, usize> = HashMap::new();
        for (parent_id, is_active) in proposed.values() {
            if *is_active {
                *active_by_parent.entry(*parent_id).or_default() += 1;
            }
        }
        if active_by_parent.values().any(|count| *count > 1) {
            Err("only one active row is allowed per parent".to_owned())
        } else {
            Ok(())
        }
    }
}

/// Optimistic concurrency over the set: an update must carry the current
/// revision, and the accepted write advances it.
#[derive(Clone)]
struct RevisionGuard;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for RevisionGuard {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        for entry in write_set {
            let WriteSetEntry::Update { old_row, row } = entry else {
                continue;
            };
            let current = old_row.revision;
            if !matches!(row.revision, ActiveValue::Set(expected) if expected == current) {
                return Err("stale revision".to_owned());
            }
            row.revision = Set(current + 1);
        }
        Ok(())
    }
}

/// Amends every row in the set — a per-set stamp no per-row slot can apply.
#[derive(Clone)]
struct StampSet;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for StampSet {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        for entry in write_set {
            entry.row_mut().stamp = Set(Some("amended-as-a-set".to_owned()));
        }
        Ok(())
    }
}

/// Three rules in one slot: with one serializer per entity, composition
/// order is source order and the first rejection wins.
#[derive(Clone)]
struct OrderedRules {
    first: Arc<AtomicUsize>,
    blocker: Arc<AtomicUsize>,
    skipped: Arc<AtomicUsize>,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for OrderedRules {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        _write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        self.first.fetch_add(1, Ordering::SeqCst);

        self.blocker.fetch_add(1, Ordering::SeqCst);
        if true {
            return Err("first block".to_owned());
        }

        self.skipped.fetch_add(1, Ordering::SeqCst);
        Err("later block".to_owned())
    }
}

#[derive(Clone)]
struct RejectEverySet;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for RejectEverySet {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        _write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        Err("write rows only".to_owned())
    }
}

/// Observes that a delete write set carries every fetched old row.
#[derive(Clone)]
struct ObserveDelete(Arc<AtomicUsize>);

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for ObserveDelete {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        let all_deletes_of_parent_42 = write_set.iter().all(|entry| {
            matches!(
                entry,
                WriteSetEntry::Delete { old_row, .. } if old_row.parent_id == 42
            )
        });
        if !write_set.is_empty() && all_deletes_of_parent_42 {
            self.0.store(write_set.len(), Ordering::SeqCst);
        }
        Ok(())
    }
}

fn registered<S>(serializer: S) -> ViewSerializers
where
    S: Serializer<write_rows::ActiveModel> + 'static,
{
    ViewSerializers::default().serializer::<write_rows::ActiveModel, _>(serializer)
}

async fn create(
    schema: &seaography::async_graphql::dynamic::Schema,
    parent_id: i64,
    active: bool,
    revision: i32,
) -> seaography::async_graphql::Response {
    schema
        .execute(format!(
            r#"mutation {{ writeRowsCreateOne(data: {{ parentId: {parent_id}, active: {active}, revision: {revision} }}) {{ id }} }}"#
        ))
        .await
}

#[tokio::test]
async fn sibling_uniqueness_blocks_create_and_update_and_rolls_back() {
    let schema = schema_with(OneActivePerParent).await;
    assert!(create(&schema, 7, true, 1).await.errors.is_empty());

    let rejected_create = create(&schema, 7, true, 1).await;
    assert_eq!(rejected_create.errors.len(), 1);
    assert!(rejected_create.errors[0]
        .message
        .contains("only one active row is allowed per parent"));

    assert!(create(&schema, 7, false, 1).await.errors.is_empty());
    let rejected_update = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { active: true }, filter: { id: { eq: 2 } }) { id active } }"#,
        )
        .await;
    assert_eq!(rejected_update.errors.len(), 1);

    let response = schema
        .execute(r#"query { writeRows { nodes { id active } } }"#)
        .await;
    let data = serde_json::to_value(response.data).expect("serialize rows");
    assert_eq!(
        data["writeRows"]["nodes"],
        serde_json::json!([
            { "id": 1, "active": true },
            { "id": 2, "active": false }
        ]),
        "both rejected mutations must roll back"
    );
}

#[tokio::test]
async fn revision_guard_blocks_stale_and_advances_current_revision() {
    let schema = schema_with(RevisionGuard).await;
    assert!(create(&schema, 1, false, 4).await.errors.is_empty());

    let stale = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { revision: 3 }, filter: { id: { eq: 1 } }) { revision } }"#,
        )
        .await;
    assert_eq!(stale.errors.len(), 1);
    assert!(stale.errors[0].message.contains("stale revision"));

    let current = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { revision: 4 }, filter: { id: { eq: 1 } }) { revision } }"#,
        )
        .await;
    assert!(current.errors.is_empty(), "{:?}", current.errors);
    let data = serde_json::to_value(current.data).expect("serialize update");
    assert_eq!(data["writeRowsUpdate"][0]["revision"], 5);
}

#[tokio::test]
async fn amendments_apply_to_every_row_in_the_set() {
    let schema = schema_with(StampSet).await;
    assert!(create(&schema, 9, false, 1).await.errors.is_empty());
    assert!(create(&schema, 9, false, 1).await.errors.is_empty());

    let response = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { active: true }, filter: { parentId: { eq: 9 } }) { stamp } }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize update");
    assert_eq!(
        data["writeRowsUpdate"],
        serde_json::json!([
            { "stamp": "amended-as-a-set" },
            { "stamp": "amended-as-a-set" }
        ])
    );
}

#[tokio::test]
async fn rules_run_in_source_order_and_stop_at_the_first_rejection() {
    let first = Arc::new(AtomicUsize::new(0));
    let blocker = Arc::new(AtomicUsize::new(0));
    let skipped = Arc::new(AtomicUsize::new(0));
    let schema = schema_with(OrderedRules {
        first: first.clone(),
        blocker: blocker.clone(),
        skipped: skipped.clone(),
    })
    .await;

    let response = create(&schema, 1, false, 1).await;
    assert_eq!(response.errors.len(), 1);
    assert!(response.errors[0].message.contains("first block"));
    assert_eq!(first.load(Ordering::SeqCst), 1);
    assert_eq!(blocker.load(Ordering::SeqCst), 1);
    assert_eq!(skipped.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn entity_scoped_serializer_cannot_observe_or_block_another_entity() {
    let schema = schema_with_two_entities(RejectEverySet).await;

    let unrelated = schema
        .execute(r#"mutation { probesCreateOne(data: { value: "allowed" }) { id } }"#)
        .await;
    assert!(unrelated.errors.is_empty(), "{:?}", unrelated.errors);

    let scoped = create(&schema, 1, false, 1).await;
    assert_eq!(scoped.errors.len(), 1);
    assert!(scoped.errors[0].message.contains("write rows only"));
}

#[tokio::test]
async fn delete_write_set_exposes_fetched_old_rows() {
    let seen = Arc::new(AtomicUsize::new(0));
    let schema = schema_with(ObserveDelete(seen.clone())).await;
    assert!(create(&schema, 42, false, 1).await.errors.is_empty());
    assert!(create(&schema, 42, false, 1).await.errors.is_empty());

    let response = schema
        .execute(r#"mutation { writeRowsDelete(filter: { parentId: { eq: 42 } }) }"#)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
}
