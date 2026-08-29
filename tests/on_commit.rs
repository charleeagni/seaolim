//! The serializer's `on_commit()` observes committed rows: it fires after
//! the mutation's transaction commits, once per affected row, carrying the
//! row as persisted (post-amendment; for delete, the row that died) — and
//! never for an aborted mutation. Callers attach a fresh [`SignalBuffer`]
//! per request; delivery rides that buffer's capture/drain machinery.

mod common;

use std::sync::{Arc, LazyLock, Mutex};

use common::probes;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, DatabaseConnection,
    DatabaseTransaction, EntityTrait,
};
use seaography::{
    async_graphql::{
        dynamic::{ResolverContext, Schema},
        extensions::{Extension, ExtensionContext, ExtensionFactory, NextResolve, ResolveInfo},
        Request, ServerResult, Value,
    },
    Builder, BuilderContext, LifecycleHooks, LifecycleHooksInterface, OperationType,
};

use seaolim::{
    register_hooked_create_one, register_hooked_delete, register_hooked_update,
    register_restricted_model_mutation, string_argument, ModelWrite, PreparedModelWrite,
    RestrictedModelMutation, RestrictedMutationField, Serializer, SignalBuffer, ViewSerializers,
    WriteSetEntry,
};

type SeenEvents = Arc<Mutex<Vec<(OperationType, String)>>>;

/// The probes serializer: one cross-row amendment plus a post-commit
/// observer delivering into the test's sink.
struct ProbesSerializer {
    seen: SeenEvents,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<probes::ActiveModel> for ProbesSerializer {
    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, probes::ActiveModel>],
    ) -> Result<(), String> {
        for entry in write_set {
            if let WriteSetEntry::Update { row, .. } = entry {
                if matches!(&row.value, Set(value) if value == "before-set-rule") {
                    row.value = Set("after-set-rule".to_owned());
                }
            }
        }
        Ok(())
    }

    async fn on_commit(&self, action: OperationType, row: &probes::Model) {
        self.seen
            .lock()
            .expect("events poisoned")
            .push((action, row.value.clone()));
    }
}

fn probes_serializers(seen: SeenEvents) -> ViewSerializers {
    ViewSerializers::default().serializer::<probes::ActiveModel, _>(ProbesSerializer { seen })
}

fn request(query: &str) -> Request {
    Request::new(query).data(SignalBuffer::default())
}

#[tokio::test]
async fn on_commit_carries_the_persisted_row_on_create_update_and_delete() {
    static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(BuilderContext::default);
    let seen = SeenEvents::default();
    let database = common::database_with_probes().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        probes_serializers(seen.clone()),
    );
    register_hooked_update::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        probes_serializers(seen.clone()),
    );
    register_hooked_delete::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        probes_serializers(seen.clone()),
    );
    let schema = builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build on-commit schema");

    for mutation in [
        r#"mutation { probesCreateOne(data: { value: "hello" }) { id } }"#,
        r#"mutation { probesUpdate(data: { value: "renamed" }, filter: { id: { eq: 1 } }) { id } }"#,
        r#"mutation { probesUpdate(data: { value: "before-set-rule" }, filter: { id: { eq: 1 } }) { id } }"#,
        r#"mutation { probesDelete(filter: { id: { eq: 1 } }) }"#,
    ] {
        let response = schema.execute(request(mutation)).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }

    let seen = seen.lock().expect("events poisoned").clone();
    assert_eq!(
        seen,
        vec![
            (OperationType::Create, "hello".to_owned()),
            (OperationType::Update, "renamed".to_owned()),
            (OperationType::Update, "after-set-rule".to_owned()),
            (OperationType::Delete, "after-set-rule".to_owned()),
        ],
        "each slot must observe the row as persisted, post-amendment"
    );
}

/// Rejects created rows whose value is "out-of-scope" through the
/// `entity_filter(Create)` re-select — an abort that fires after the row
/// has already been captured for `on_commit` delivery.
struct RejectOutOfScopeCreates;

#[sea_orm::prelude::async_trait::async_trait]
impl LifecycleHooksInterface for RejectOutOfScopeCreates {
    fn entity_filter(
        &self,
        _ctx: &ResolverContext,
        _entity: &str,
        action: OperationType,
    ) -> Option<Condition> {
        (action == OperationType::Create)
            .then(|| Condition::all().add(probes::Column::Value.ne("out-of-scope")))
    }
}

#[allow(clippy::field_reassign_with_default)]
static SCOPED_CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(RejectOutOfScopeCreates);
    context
});

/// A flat create whose GraphQL field is nullable: its abort is contained as a
/// field error instead of nulling the mutation root, so later serial fields
/// in the same request still execute.
struct CreateProbe;

#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelMutation<probes::Entity, probes::ActiveModel> for CreateProbe {
    async fn prepare(
        &self,
        ctx: &ResolverContext<'_>,
        _transaction: &DatabaseTransaction,
    ) -> seaography::async_graphql::Result<PreparedModelWrite<probes::ActiveModel, probes::Model>>
    {
        Ok(PreparedModelWrite::new(
            ModelWrite::Insert(probes::ActiveModel {
                value: Set(ctx.args.try_get("value")?.string()?.to_owned()),
                ..Default::default()
            }),
            (),
        ))
    }
}

/// Contains `create_probe` field errors so the request's remaining serial
/// mutation fields still execute. async-graphql's dynamic executor fails the
/// whole request on the first field error, which would end the request
/// before a stale buffered row could surface; error-masking extensions like
/// this one are the request shape under which a phantom delivery manifests.
struct ContainCreateProbeErrors;

impl ExtensionFactory for ContainCreateProbeErrors {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(ContainCreateProbeErrorsExtension)
    }
}

struct ContainCreateProbeErrorsExtension;

#[sea_orm::prelude::async_trait::async_trait]
impl Extension for ContainCreateProbeErrorsExtension {
    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let contain = info.name == "create_probe";
        match next.run(ctx, info).await {
            Err(_) if contain => Ok(None),
            other => other,
        }
    }
}

fn scoped_schema(database: DatabaseConnection, seen: SeenEvents) -> Schema {
    let mut builder = Builder::new(&SCOPED_CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        probes_serializers(seen.clone()),
    );
    register_hooked_update::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        probes_serializers(seen.clone()),
    );
    register_restricted_model_mutation::<probes::Entity, probes::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("create_probe", OperationType::Create)
            .argument(string_argument("value"))
            .nullable(),
        CreateProbe,
        probes_serializers(seen),
    );
    builder
        .schema_builder()
        .data(database)
        .extension(ContainCreateProbeErrors)
        .finish()
        .expect("build scoped on-commit schema")
}

#[tokio::test]
async fn aborted_mutation_never_reaches_on_commit_even_within_the_same_request() {
    let database = common::database_with_probes().await;
    probes::ActiveModel {
        value: Set("seed".to_owned()),
        ..Default::default()
    }
    .insert(&database)
    .await
    .expect("seed probe row");
    let seen = SeenEvents::default();
    let schema = scoped_schema(database.clone(), seen.clone());

    let response = schema
        .execute(request(
            r#"mutation {
                first: create_probe(value: "out-of-scope") { id }
                second: probesUpdate(data: { value: "renamed" }, filter: { id: { eq: 1 } }) { id }
            }"#,
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let rows = probes::Entity::find()
        .all(&database)
        .await
        .expect("read probe rows");
    assert_eq!(rows.len(), 1, "the rejected create must not persist a row");
    assert_eq!(rows[0].value, "renamed", "the second mutation must commit");
    let seen = seen.lock().expect("events poisoned").clone();
    assert_eq!(
        seen,
        vec![(OperationType::Update, "renamed".to_owned())],
        "the aborted create's captured row must not surface through on_commit"
    );
}

#[tokio::test]
async fn two_successful_mutations_in_one_request_deliver_two_labeled_observations() {
    let seen = SeenEvents::default();
    let schema = scoped_schema(common::database_with_probes().await, seen.clone());

    let response = schema
        .execute(request(
            r#"mutation {
                first: probesCreateOne(data: { value: "first-write" }) { id }
                second: probesUpdate(data: { value: "second-write" }, filter: { id: { eq: 1 } }) { id }
            }"#,
        ))
        .await;

    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let seen = seen.lock().expect("events poisoned").clone();
    assert_eq!(
        seen,
        vec![
            (OperationType::Create, "first-write".to_owned()),
            (OperationType::Update, "second-write".to_owned()),
        ]
    );
}

#[tokio::test]
async fn restricted_create_delivers_on_commit_with_the_persisted_row() {
    let seen = SeenEvents::default();
    let schema = scoped_schema(common::database_with_probes().await, seen.clone());

    let response = schema
        .execute(request(
            r#"mutation { create_probe(value: "kept") { value } }"#,
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        seen.lock().expect("events poisoned").clone(),
        vec![(OperationType::Create, "kept".to_owned())]
    );
}
