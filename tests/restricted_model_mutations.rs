mod common;

use std::sync::{LazyLock, Mutex};

use common::probes;
use sea_orm::{ActiveValue::Set, DatabaseTransaction};
use seaography::{
    async_graphql::{dynamic::ResolverContext, Request},
    Builder, BuilderContext, LifecycleHooks, OperationType,
};
use seaolim::{
    register_restricted_model_mutation, string_argument, ComposedHooks, ModelWrite,
    PreparedModelWrite, RestrictedModelMutation, RestrictedMutationField, SignalBuffer, Signals,
};

static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let signals = Signals::default().on_with_context(
        "Probes",
        |_ctx, _action, row: Option<probes::ActiveModel>| async move {
            if let Some(Set(value)) = row.map(|row| row.value) {
                SEEN.lock().expect("seen poisoned").push(value);
            }
        },
    );
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(ComposedHooks::default().add(signals));
    context
});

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

#[tokio::test]
async fn restricted_builder_owns_the_resolver_and_preserves_a_flat_field() {
    SEEN.lock().expect("seen poisoned").clear();
    let database = common::database_with_probes().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_restricted_model_mutation::<probes::Entity, probes::ActiveModel, _>(
        &mut builder,
        RestrictedMutationField::new("create_probe", OperationType::Create)
            .argument(string_argument("value")),
        CreateProbe,
    );
    let schema = builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build restricted schema");

    assert!(schema
        .sdl()
        .contains("create_probe(value: String!): Probes!"));
    let response = schema
        .execute(
            Request::new(r#"mutation { create_probe(value: "kept") { value } }"#)
                .data(SignalBuffer::default()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(*SEEN.lock().expect("seen poisoned"), vec!["kept"]);
}
