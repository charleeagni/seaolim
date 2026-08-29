//! The hooked update/delete builders must be SDL-identical to upstream's
//! generated bundle (drift pin) and must drive the serializer slots on the
//! paths upstream skips: update persistence through `update()`, delete
//! vetoes through list-level `validate`, and `entity_filter` on create.

mod common;

use std::sync::LazyLock;

use common::probes;
use sea_orm::{ColumnTrait, Condition, DatabaseTransaction, Set};
use seaography::{
    async_graphql, async_graphql::dynamic::ResolverContext, Builder, BuilderContext,
    LifecycleHooks, LifecycleHooksInterface, OperationType,
};

use seaolim::{
    register_generated_mutations, register_hooked_create_one, register_hooked_delete,
    register_hooked_update, DefaultUpdate, GeneratedMutations, Serializer, Serializers,
    WriteSetEntry,
};

/// The probes data contract for these tests: updates are stamped around the
/// default save, and rows whose value is "keep" refuse deletion.
struct ProbeRules;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<probes::ActiveModel> for ProbeRules {
    async fn update(
        &self,
        _old_row: &probes::Model,
        mut row: probes::ActiveModel,
        default_update: DefaultUpdate<'_, probes::ActiveModel>,
    ) -> async_graphql::Result<probes::Model> {
        row.stamp = Set(Some("updated-by-serializer".to_owned()));
        default_update.call(row).await
    }

    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, probes::ActiveModel>],
    ) -> Result<(), String> {
        for entry in write_set {
            if let WriteSetEntry::Delete { old_row, .. } = entry {
                if old_row.value == "keep" {
                    return Err("row is protected".to_owned());
                }
            }
        }
        Ok(())
    }
}

/// Scopes creates: rows with value "forbidden" are outside the caller's
/// visible set, so creating one must fail. Entity filters stay Seaography
/// lifecycle configuration, not serializer slots.
struct CreateScope;

impl LifecycleHooksInterface for CreateScope {
    fn entity_filter(
        &self,
        _ctx: &ResolverContext,
        _entity: &str,
        action: OperationType,
    ) -> Option<Condition> {
        (action == OperationType::Create)
            .then(|| Condition::all().add(probes::Column::Value.ne("forbidden")))
    }
}

#[allow(clippy::field_reassign_with_default)]
fn context_with(hooks: LifecycleHooks) -> BuilderContext {
    let mut context = BuilderContext::default();
    context.hooks = hooks;
    context
}

static PLAIN: LazyLock<BuilderContext> = LazyLock::new(BuilderContext::default);
static SCOPED: LazyLock<BuilderContext> =
    LazyLock::new(|| context_with(LifecycleHooks::new(CreateScope)));

/// Full bundle, with create-one, update, and delete served by the hooked
/// builders and create-batch by the generated one.
async fn hooked_schema(
    context: &'static BuilderContext,
    serializers: Serializers,
) -> seaography::async_graphql::dynamic::Schema {
    let database = common::database_with_probes().await;
    let mut builder = Builder::new(context, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_generated_mutations::<probes::Entity, probes::ActiveModel>(
        &mut builder,
        GeneratedMutations {
            create_one: false,
            create_batch: true,
            update: false,
            delete: false,
        },
    );
    register_hooked_update::<probes::Entity, probes::ActiveModel>(&mut builder);
    register_hooked_delete::<probes::Entity, probes::ActiveModel>(&mut builder);
    builder
        .schema_builder()
        .data(database)
        .data(serializers)
        .finish()
        .expect("build hooked schema")
}

fn probe_rules() -> Serializers {
    Serializers::default().register::<probes::ActiveModel, _>(ProbeRules)
}

#[tokio::test]
async fn hooked_bundle_is_sdl_identical_to_native_bundle() {
    assert_eq!(
        hooked_schema(&PLAIN, probe_rules()).await.sdl(),
        common::probes_schema(&PLAIN).await.sdl()
    );
}

#[tokio::test]
async fn update_runs_the_serializer_slot_per_row() {
    let schema = hooked_schema(&PLAIN, probe_rules()).await;

    let response = schema
        .execute(r#"mutation { probesCreateOne(data: { value: "a" }) { id } }"#)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let response = schema
        .execute(
            r#"mutation {
                probesUpdate(data: { value: "b" }, filter: { id: { eq: 1 } }) { value stamp }
            }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize");
    assert_eq!(
        data["probesUpdate"],
        serde_json::json!([{ "value": "b", "stamp": "updated-by-serializer" }])
    );
}

#[tokio::test]
async fn create_enforces_the_entity_filter() {
    let schema = hooked_schema(&SCOPED, probe_rules()).await;

    let allowed = schema
        .execute(r#"mutation { probesCreateOne(data: { value: "fine" }) { value } }"#)
        .await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);

    let rejected = schema
        .execute(r#"mutation { probesCreateOne(data: { value: "forbidden" }) { value } }"#)
        .await;
    assert_eq!(rejected.errors.len(), 1);
    assert!(rejected.errors[0]
        .message
        .contains("outside the caller's scope"));

    let rows = schema
        .execute(r#"query { probes { nodes { value } } }"#)
        .await;
    let data = serde_json::to_value(rows.data).expect("serialize");
    assert_eq!(
        data["probes"]["nodes"],
        serde_json::json!([{ "value": "fine" }]),
        "rejected create must not persist"
    );
}

#[tokio::test]
async fn delete_lets_the_serializer_veto_individual_rows() {
    let schema = hooked_schema(&PLAIN, probe_rules()).await;

    for value in ["keep", "discard"] {
        let response = schema
            .execute(format!(
                r#"mutation {{ probesCreateOne(data: {{ value: "{value}" }}) {{ id }} }}"#
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }

    let vetoed = schema
        .execute(r#"mutation { probesDelete(filter: { value: { eq: "keep" } }) }"#)
        .await;
    assert_eq!(vetoed.errors.len(), 1);
    assert!(vetoed.errors[0].message.contains("row is protected"));

    let allowed = schema
        .execute(r#"mutation { probesDelete(filter: { value: { eq: "discard" } }) }"#)
        .await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
    let data = serde_json::to_value(allowed.data).expect("serialize");
    assert_eq!(data["probesDelete"], 1);

    let remaining = schema
        .execute(r#"query { probes { nodes { value } } }"#)
        .await;
    let data = serde_json::to_value(remaining.data).expect("serialize");
    assert_eq!(
        data["probes"]["nodes"],
        serde_json::json!([{ "value": "keep" }])
    );
}
