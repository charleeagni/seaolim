//! Signals deliver the saved row on create — and, when the hooked builders
//! serve update/delete, on those paths too (the row as written for update,
//! the row about to die for delete).

mod common;

use std::sync::{Arc, LazyLock, Mutex};

use common::probes;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, DatabaseConnection, DatabaseTransaction,
    EntityTrait, Set,
};
use seaography::{
    async_graphql::{
        dynamic::{ResolverContext, Schema},
        extensions::{Extension, ExtensionContext, ExtensionFactory, NextResolve, ResolveInfo},
        Request, ServerResult, Value,
    },
    Builder, BuilderContext, GuardAction, LifecycleHooks, LifecycleHooksInterface, OperationType,
};

use seaolim::{
    register_hooked_create_one, register_hooked_delete, register_hooked_update,
    register_restricted_model_mutation, string_argument, ComposedHooks, ComposedWriteSetHooks,
    ModelWrite, PreparedModelWrite, RestrictedModelMutation, RestrictedMutationField, SignalBuffer,
    Signals, WriteSetHook, WriteSetRow,
};

type SeenEvents = Arc<Mutex<Vec<(OperationType, Option<String>)>>>;

static SEEN: LazyLock<SeenEvents> = LazyLock::new(SeenEvents::default);

#[allow(clippy::field_reassign_with_default)]
static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let seen = SEEN.clone();
    let signals =
        Signals::default().on("Probes", move |action, row: Option<probes::ActiveModel>| {
            let seen = seen.clone();
            async move {
                let value = row.and_then(|row| match row.value {
                    ActiveValue::Set(value) | ActiveValue::Unchanged(value) => Some(value),
                    _ => None,
                });
                seen.lock().expect("events poisoned").push((action, value));
            }
        });
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(ComposedHooks::default().add(signals));
    context
});

struct AmendSignalPayload;

#[sea_orm::prelude::async_trait::async_trait]
impl WriteSetHook for AmendSignalPayload {
    async fn before_write_set(
        &self,
        _ctx: &ResolverContext,
        _entity: &str,
        action: OperationType,
        _transaction: &DatabaseTransaction,
        rows: &mut [WriteSetRow<'_>],
    ) -> GuardAction {
        if action == OperationType::Update {
            for row in rows {
                if let Some(active) = row.active_model_mut::<probes::ActiveModel>() {
                    if matches!(&active.value, ActiveValue::Set(value) if value == "before-set-hook")
                    {
                        active.value = Set("after-set-hook".to_owned());
                    }
                }
            }
        }
        GuardAction::Allow
    }
}

fn request(query: &str) -> Request {
    Request::new(query).data(SignalBuffer::default())
}

#[tokio::test]
async fn signals_carry_the_row_on_create_update_and_delete() {
    let database = common::database_with_probes().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_hooked_update::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_hooked_delete::<probes::Entity, probes::ActiveModel>(&mut builder);
    let schema = builder
        .schema_builder()
        .data(database)
        .data(ComposedWriteSetHooks::default().add_for::<probes::Entity>(AmendSignalPayload))
        .finish()
        .expect("build signals schema");

    for mutation in [
        r#"mutation { probesCreateOne(data: { value: "hello" }) { id } }"#,
        r#"mutation { probesUpdate(data: { value: "renamed" }, filter: { id: { eq: 1 } }) { id } }"#,
        r#"mutation { probesUpdate(data: { value: "before-set-hook" }, filter: { id: { eq: 1 } }) { id } }"#,
        r#"mutation { probesDelete(filter: { id: { eq: 1 } }) }"#,
    ] {
        let response = schema.execute(request(mutation)).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }

    let seen = SEEN.lock().expect("events poisoned").clone();
    assert_eq!(
        seen,
        vec![
            (OperationType::Create, Some("hello".to_owned())),
            (OperationType::Update, Some("renamed".to_owned())),
            (OperationType::Update, Some("after-set-hook".to_owned())),
            (OperationType::Delete, Some("after-set-hook".to_owned())),
        ]
    );
}

/// Rejects created rows whose value is "out-of-scope" through the
/// `entity_filter(Create)` re-select — an abort that fires after the save
/// hook has already captured the row into the [`SignalBuffer`].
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

/// Signals context delivering into a per-request sink, so tests sharing this
/// static context cannot see each other's events.
#[allow(clippy::field_reassign_with_default)]
static SCOPED_CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let signals = Signals::default().on_with_context(
        "Probes",
        |ctx, action, row: Option<probes::ActiveModel>| {
            let sink = ctx.data::<SeenEvents>().ok().cloned();
            async move {
                let value = row.and_then(|row| match row.value {
                    ActiveValue::Set(value) | ActiveValue::Unchanged(value) => Some(value),
                    _ => None,
                });
                if let Some(sink) = sink {
                    sink.lock().expect("events poisoned").push((action, value));
                }
            }
        },
    );
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(
        ComposedHooks::default()
            .add(signals)
            .add(RejectOutOfScopeCreates),
    );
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
/// this one are the request shape under which the phantom signal manifests.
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

fn scoped_schema(database: DatabaseConnection) -> Schema {
    let mut builder = Builder::new(&SCOPED_CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_hooked_update::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_restricted_model_mutation::<probes::Entity, probes::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("create_probe", OperationType::Create)
            .argument(string_argument("value"))
            .nullable(),
        CreateProbe,
    );
    builder
        .schema_builder()
        .data(database)
        .extension(ContainCreateProbeErrors)
        .finish()
        .expect("build scoped signals schema")
}

#[tokio::test]
async fn aborted_mutation_leaves_no_phantom_signal_for_the_next_in_the_same_request() {
    let database = common::database_with_probes().await;
    probes::ActiveModel {
        value: Set("seed".to_owned()),
        ..Default::default()
    }
    .insert(&database)
    .await
    .expect("seed probe row");
    let schema = scoped_schema(database.clone());

    let seen = SeenEvents::default();
    let request = Request::new(
        r#"mutation {
            first: create_probe(value: "out-of-scope") { id }
            second: probesUpdate(data: { value: "renamed" }, filter: { id: { eq: 1 } }) { id }
        }"#,
    )
    .data(SignalBuffer::default())
    .data(seen.clone());
    let response = schema.execute(request).await;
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
        vec![(OperationType::Update, Some("renamed".to_owned()))],
        "the aborted create's captured row must not surface as an update signal"
    );
}

#[tokio::test]
async fn two_successful_mutations_in_one_request_deliver_two_labeled_signals() {
    let schema = scoped_schema(common::database_with_probes().await);

    let seen = SeenEvents::default();
    let request = Request::new(
        r#"mutation {
            first: probesCreateOne(data: { value: "first-write" }) { id }
            second: probesUpdate(data: { value: "second-write" }, filter: { id: { eq: 1 } }) { id }
        }"#,
    )
    .data(SignalBuffer::default())
    .data(seen.clone());
    let response = schema.execute(request).await;

    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let seen = seen.lock().expect("events poisoned").clone();
    assert_eq!(
        seen,
        vec![
            (OperationType::Create, Some("first-write".to_owned())),
            (OperationType::Update, Some("second-write".to_owned())),
        ]
    );
}
