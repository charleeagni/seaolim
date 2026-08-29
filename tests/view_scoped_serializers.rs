//! CDN-5 view-scoped serializer acceptance tests.
//!
//! The multi-model action case stays in
//! `actions::one_action_resolves_each_model_against_its_own_binding`. The
//! rollback case stays in
//! `on_commit::aborted_mutation_never_reaches_on_commit_even_within_the_same_request`.
//! SDL parity stays in the existing hooked, restricted, set, and selective
//! mutation suites so those byte-for-byte expectations remain unchanged.

mod common;

use std::sync::{Arc, LazyLock, Mutex};

use common::write_rows;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ActiveValue::Set, DatabaseConnection, DatabaseTransaction,
    EntityTrait, IntoActiveModel,
};
use seaography::{
    async_graphql::{self, dynamic::ResolverContext, Request},
    Builder, BuilderContext, OperationType,
};
use seaolim::{
    id_argument, register_action, register_generated_mutations, register_hooked_create_one,
    register_hooked_update, register_restricted_model_mutation,
    register_restricted_model_set_mutation, Action, ActionContext, ActionField, DefaultCreate,
    DefaultUpdate, GeneratedMutations, ModelSetWrite, ModelWrite, PreparedModelSet,
    PreparedModelWrite, RestrictedModelMutation, RestrictedModelSetMutation,
    RestrictedMutationField, Serializer, SignalBuffer, ViewSerializers, WriteSetEntry,
};

static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(BuilderContext::default);

#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotEvent {
    owner: &'static str,
    slot: &'static str,
    row_id: i64,
}

#[derive(Clone, Default)]
struct SlotLog(Arc<Mutex<Vec<SlotEvent>>>);

impl SlotLog {
    fn record(&self, owner: &'static str, slot: &'static str, row_id: i64) {
        self.0.lock().expect("slot log poisoned").push(SlotEvent {
            owner,
            slot,
            row_id,
        });
    }

    fn entries(&self) -> Vec<SlotEvent> {
        self.0.lock().expect("slot log poisoned").clone()
    }
}

fn active_id(row: &write_rows::ActiveModel) -> Option<i64> {
    match &row.id {
        ActiveValue::Set(id) | ActiveValue::Unchanged(id) => Some(*id),
        ActiveValue::NotSet => None,
    }
}

struct RecordingSerializer {
    owner: &'static str,
    log: SlotLog,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for RecordingSerializer {
    fn validate(
        &self,
        row: &mut write_rows::ActiveModel,
        old_row: Option<&write_rows::Model>,
    ) -> Result<(), String> {
        self.log.record(
            self.owner,
            "validate",
            old_row
                .map(|row| row.id)
                .or_else(|| active_id(row))
                .unwrap_or(0),
        );
        Ok(())
    }

    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        for entry in write_set {
            let row_id = if let Some(old_row) = entry.old_row() {
                old_row.id
            } else {
                active_id(entry.row_mut()).unwrap_or(0)
            };
            self.log.record(self.owner, "validate_list", row_id);
        }
        Ok(())
    }

    async fn create(
        &self,
        row: write_rows::ActiveModel,
        default_create: DefaultCreate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        self.log
            .record(self.owner, "create", active_id(&row).unwrap_or(0));
        default_create.call(row).await
    }

    async fn update(
        &self,
        old_row: &write_rows::Model,
        row: write_rows::ActiveModel,
        default_update: DefaultUpdate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        self.log.record(self.owner, "update", old_row.id);
        default_update.call(row).await
    }

    async fn on_commit(&self, _action: OperationType, row: &write_rows::Model) {
        self.log.record(self.owner, "on_commit", row.id);
    }
}

fn recording_bindings(owner: &'static str, log: SlotLog) -> ViewSerializers {
    ViewSerializers::default()
        .serializer::<write_rows::ActiveModel, _>(RecordingSerializer { owner, log })
}

async fn seed_rows(database: &DatabaseConnection, ids: &[i64]) {
    for id in ids {
        write_rows::ActiveModel {
            id: Set(*id),
            parent_id: Set(*id),
            active: Set(false),
            revision: Set(0),
            stamp: Set(None),
        }
        .insert(database)
        .await
        .expect("seed write row");
    }
}

struct UpdateByArgument {
    stamp: &'static str,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Action<write_rows::Entity> for UpdateByArgument {
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<write_rows::Model>> {
        let row = ctx
            .get_object::<write_rows::Entity>(ctx.required_id("id")?)
            .await?;
        ctx.get_serializer_for(
            row.clone(),
            write_rows::ActiveModel {
                revision: Set(row.revision + 1),
                stamp: Set(Some(self.stamp.to_owned())),
                ..Default::default()
            },
        )
        .save()
        .await
        .map(Some)
    }
}

fn register_update_action(
    builder: &mut Builder,
    name: &'static str,
    stamp: &'static str,
    bindings: ViewSerializers,
) {
    register_action::<write_rows::Entity, _>(
        builder,
        ActionField::new(name, OperationType::Update).argument(id_argument("id")),
        UpdateByArgument { stamp },
        bindings,
    );
}

fn request(query: impl Into<String>) -> Request {
    Request::new(query).data(SignalBuffer::default())
}

async fn two_action_schema(log: SlotLog) -> (async_graphql::dynamic::Schema, DatabaseConnection) {
    let database = common::database_with_write_rows().await;
    seed_rows(&database, &[1, 2, 3, 4, 5, 6]).await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_update_action(
        &mut builder,
        "updateWorkItemA",
        "a",
        recording_bindings("A", log.clone()),
    );
    register_update_action(
        &mut builder,
        "updateWorkItemB",
        "b",
        recording_bindings("B", log),
    );
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .finish()
        .expect("build two-view schema");
    (schema, database)
}

fn two_updates(a_id: i64, b_id: i64) -> String {
    format!(
        "mutation {{ a: updateWorkItemA(id: {a_id}) {{ id }} b: updateWorkItemB(id: {b_id}) {{ id }} }}"
    )
}

fn slots_for(log: &SlotLog, owner: &'static str, row_id: i64) -> Vec<&'static str> {
    log.entries()
        .into_iter()
        .filter(|event| event.owner == owner && event.row_id == row_id)
        .map(|event| event.slot)
        .collect()
}

#[tokio::test]
async fn same_model_views_keep_every_slot_attributed_in_one_and_concurrent_requests() {
    let log = SlotLog::default();
    let (schema, _database) = two_action_schema(log.clone()).await;

    let response = schema.execute(request(two_updates(1, 2))).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let (first, second) = tokio::join!(
        schema.execute(request(two_updates(3, 4))),
        schema.execute(request(two_updates(5, 6))),
    );
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert!(second.errors.is_empty(), "{:?}", second.errors);

    for (owner, ids) in [("A", [1, 3, 5]), ("B", [2, 4, 6])] {
        for row_id in ids {
            assert_eq!(
                slots_for(&log, owner, row_id),
                ["validate", "validate_list", "update", "on_commit"],
                "slot attribution for view {owner}, row {row_id}"
            );
        }
    }
}

#[derive(Clone, Copy)]
struct SharedRules;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for SharedRules {
    fn validate(
        &self,
        row: &mut write_rows::ActiveModel,
        _old_row: Option<&write_rows::Model>,
    ) -> Result<(), String> {
        row.stamp = Set(Some("shared-rules".to_owned()));
        Ok(())
    }
}

#[tokio::test]
async fn one_unit_serializer_type_can_be_bound_to_two_views() {
    let database = common::database_with_write_rows().await;
    seed_rows(&database, &[1, 2]).await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    for (name, stamp) in [("updateWorkItemA", "a"), ("updateWorkItemB", "b")] {
        register_update_action(
            &mut builder,
            name,
            stamp,
            ViewSerializers::default().serializer::<write_rows::ActiveModel, _>(SharedRules),
        );
    }
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .finish()
        .expect("build shared-serializer schema");

    let response = schema.execute(request(two_updates(1, 2))).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let mut rows = write_rows::Entity::find()
        .all(&database)
        .await
        .expect("read shared-rule rows");
    rows.sort_by_key(|row| row.id);
    assert_eq!(
        rows.iter()
            .map(|row| row.stamp.as_deref())
            .collect::<Vec<_>>(),
        [Some("shared-rules"), Some("shared-rules")]
    );
}

struct InsertOne {
    parent_id: i64,
}

#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelMutation<write_rows::Entity, write_rows::ActiveModel> for InsertOne {
    async fn prepare(
        &self,
        _ctx: &ResolverContext<'_>,
        _transaction: &DatabaseTransaction,
    ) -> async_graphql::Result<PreparedModelWrite<write_rows::ActiveModel, write_rows::Model>> {
        Ok(PreparedModelWrite::new(
            ModelWrite::Insert(write_rows::ActiveModel {
                parent_id: Set(self.parent_id),
                active: Set(false),
                revision: Set(0),
                stamp: Set(None),
                ..Default::default()
            }),
            (),
        ))
    }
}

struct InsertSet {
    parent_id: i64,
}

#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelSetMutation<write_rows::Entity, write_rows::ActiveModel> for InsertSet {
    async fn prepare(
        &self,
        _ctx: &ResolverContext<'_>,
        _transaction: &DatabaseTransaction,
    ) -> async_graphql::Result<PreparedModelSet<write_rows::ActiveModel, write_rows::Model>> {
        Ok(PreparedModelSet::new(
            vec![ModelSetWrite::Insert(write_rows::ActiveModel {
                parent_id: Set(self.parent_id),
                active: Set(false),
                revision: Set(0),
                stamp: Set(None),
                ..Default::default()
            })],
            (),
        ))
    }
}

struct CreateRow {
    parent_id: i64,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Action<write_rows::Entity> for CreateRow {
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<write_rows::Model>> {
        ctx.get_serializer(write_rows::ActiveModel {
            parent_id: Set(self.parent_id),
            active: Set(false),
            revision: Set(0),
            stamp: Set(None),
            ..Default::default()
        })
        .save()
        .await
        .map(Some)
    }
}

#[tokio::test]
async fn every_unbound_path_persists_without_using_another_views_serializer() {
    let database = common::database_with_write_rows().await;
    let log = SlotLog::default();
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_hooked_create_one::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        ViewSerializers::default(),
    );
    register_restricted_model_mutation::<write_rows::Entity, write_rows::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("plainRestrictedOne", OperationType::Create),
        InsertOne { parent_id: 2 },
        ViewSerializers::default(),
    );
    register_restricted_model_set_mutation::<write_rows::Entity, write_rows::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("plainRestrictedSet", OperationType::Create),
        InsertSet { parent_id: 3 },
        ViewSerializers::default(),
    );
    register_action::<write_rows::Entity, _>(
        &mut builder,
        ActionField::new("plainAction", OperationType::Create),
        CreateRow { parent_id: 4 },
        ViewSerializers::default(),
    );
    register_action::<write_rows::Entity, _>(
        &mut builder,
        ActionField::new("boundButIdle", OperationType::Create),
        CreateRow { parent_id: 99 },
        recording_bindings("idle", log.clone()),
    );
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .finish()
        .expect("build missing-binding schema");

    let response = schema
        .execute(request(
            r#"mutation {
                hooked: writeRowsCreateOne(data: { parentId: 1, active: false, revision: 0 }) { id }
                one: plainRestrictedOne { id }
                set: plainRestrictedSet { id }
                action: plainAction { id }
            }"#,
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        write_rows::Entity::find()
            .all(&database)
            .await
            .expect("read plain rows")
            .len(),
        4
    );
    assert!(
        log.entries().is_empty(),
        "an unbound view must not fall back"
    );
}

#[derive(Clone, Default)]
struct AffinityLog(Arc<Mutex<Vec<&'static str>>>);

struct AffinitySerializer {
    log: AffinityLog,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for AffinitySerializer {
    fn validate(
        &self,
        row: &mut write_rows::ActiveModel,
        _old_row: Option<&write_rows::Model>,
    ) -> Result<(), String> {
        self.log
            .0
            .lock()
            .expect("affinity log poisoned")
            .push("validate");
        row.revision = Set(11);
        Ok(())
    }

    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, write_rows::ActiveModel>],
    ) -> Result<(), String> {
        self.log
            .0
            .lock()
            .expect("affinity log poisoned")
            .push("validate_list");
        write_set[0].row_mut().stamp = Set(Some("list-amendment".to_owned()));
        Ok(())
    }

    async fn update(
        &self,
        _old_row: &write_rows::Model,
        row: write_rows::ActiveModel,
        default_update: DefaultUpdate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        self.log
            .0
            .lock()
            .expect("affinity log poisoned")
            .push("update");
        default_update.call(row).await
    }

    async fn on_commit(&self, _action: OperationType, _row: &write_rows::Model) {
        self.log
            .0
            .lock()
            .expect("affinity log poisoned")
            .push("on_commit");
    }
}

#[tokio::test]
async fn one_bound_view_drives_both_amendments_persistence_and_on_commit() {
    let database = common::database_with_write_rows().await;
    seed_rows(&database, &[1]).await;
    let log = AffinityLog::default();
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_update_action(
        &mut builder,
        "amendWorkItem",
        "action-amendment",
        ViewSerializers::default()
            .serializer::<write_rows::ActiveModel, _>(AffinitySerializer { log: log.clone() }),
    );
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .finish()
        .expect("build affinity schema");

    let response = schema
        .execute(request(
            "mutation { amendWorkItem(id: 1) { id revision stamp } }",
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        *log.0.lock().expect("affinity log poisoned"),
        ["validate", "validate_list", "update", "on_commit"]
    );
    let row = write_rows::Entity::find_by_id(1)
        .one(&database)
        .await
        .expect("read amended row")
        .expect("amended row exists");
    assert_eq!(row.revision, 11);
    assert_eq!(row.stamp.as_deref(), Some("list-amendment"));
}

struct DirectUpdate {
    id: i64,
    revision: i32,
}

#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelMutation<write_rows::Entity, write_rows::ActiveModel> for DirectUpdate {
    async fn prepare(
        &self,
        _ctx: &ResolverContext<'_>,
        transaction: &DatabaseTransaction,
    ) -> async_graphql::Result<PreparedModelWrite<write_rows::ActiveModel, write_rows::Model>> {
        let model = write_rows::Entity::find_by_id(self.id)
            .one(transaction)
            .await?
            .expect("direct-update row exists");
        let mut active_model = model.into_active_model();
        active_model.revision = Set(self.revision);
        Ok(PreparedModelWrite::new(
            ModelWrite::Update(active_model),
            (),
        ))
    }
}

struct DirectSetUpdate {
    id: i64,
    revision: i32,
}

#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelSetMutation<write_rows::Entity, write_rows::ActiveModel> for DirectSetUpdate {
    async fn prepare(
        &self,
        _ctx: &ResolverContext<'_>,
        transaction: &DatabaseTransaction,
    ) -> async_graphql::Result<PreparedModelSet<write_rows::ActiveModel, write_rows::Model>> {
        let model = write_rows::Entity::find_by_id(self.id)
            .one(transaction)
            .await?
            .expect("direct-set row exists");
        let mut active_model = model.clone().into_active_model();
        active_model.revision = Set(self.revision);
        Ok(PreparedModelSet::new(
            vec![ModelSetWrite::Update {
                model,
                active_model,
            }],
            (),
        ))
    }
}

fn slots_for_owner(log: &SlotLog, owner: &'static str) -> Vec<&'static str> {
    log.entries()
        .into_iter()
        .filter(|event| event.owner == owner)
        .map(|event| event.slot)
        .collect()
}

#[tokio::test]
async fn generated_hooked_restricted_set_and_action_views_use_disjoint_bindings() {
    let database = common::database_with_write_rows().await;
    seed_rows(&database, &[1, 2, 3, 4]).await;
    let log = SlotLog::default();
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_generated_mutations::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        GeneratedMutations::CREATE_ONE,
        recording_bindings("generated", log.clone()),
    );
    register_hooked_update::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        recording_bindings("hooked", log.clone()),
    );
    register_restricted_model_mutation::<write_rows::Entity, write_rows::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("restrictedOne", OperationType::Update),
        DirectUpdate {
            id: 2,
            revision: 20,
        },
        recording_bindings("restricted-one", log.clone()),
    );
    register_restricted_model_set_mutation::<write_rows::Entity, write_rows::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("restrictedSet", OperationType::Update),
        DirectSetUpdate {
            id: 3,
            revision: 30,
        },
        recording_bindings("restricted-set", log.clone()),
    );
    register_update_action(
        &mut builder,
        "actionUpdate",
        "action",
        recording_bindings("action", log.clone()),
    );
    let schema = builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build uniform-lookup schema");

    let response = schema
        .execute(request(
            r#"mutation {
                generated: writeRowsCreateOne(data: { parentId: 5, active: false, revision: 0 }) { id }
                hooked: writeRowsUpdate(data: { revision: 10 }, filter: { id: { eq: 1 } }) { id }
                one: restrictedOne { id }
                set: restrictedSet { id }
                action: actionUpdate(id: 4) { id }
            }"#,
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    assert_eq!(
        slots_for_owner(&log, "generated"),
        ["validate", "validate_list", "create", "on_commit"]
    );
    assert_eq!(
        slots_for_owner(&log, "hooked"),
        ["validate", "validate_list", "update", "on_commit"]
    );
    assert_eq!(slots_for_owner(&log, "restricted-one"), ["on_commit"]);
    assert_eq!(
        slots_for_owner(&log, "restricted-set"),
        ["validate_list", "on_commit"]
    );
    assert_eq!(
        slots_for_owner(&log, "action"),
        ["validate", "validate_list", "update", "on_commit"]
    );
}
