//! The serializer's create/update slots own persistence around a callable
//! default: overrides stamp rows before the save and observe the saved row
//! after it, validate() rejects or normalizes before any persistence, and
//! the forgotten-default-call guardrail fails a slot that persists nothing
//! without saying so. Registration never changes the SDL.

mod common;

use std::sync::{Arc, LazyLock, Mutex};

use common::{write_rows, write_rows_serializer::WriteRowsSerializer};
use seaography::{async_graphql, Builder, BuilderContext};
use seaolim::{
    register_hooked_create_one, register_hooked_update, DefaultCreate, Serializer, ViewSerializers,
};

static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(BuilderContext::default);

async fn schema_with(
    serializers: (ViewSerializers, ViewSerializers),
) -> async_graphql::dynamic::Schema {
    let database = common::database_with_write_rows().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, write_rows, mutation: false);
    register_hooked_create_one::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        serializers.0,
    );
    register_hooked_update::<write_rows::Entity, write_rows::ActiveModel>(
        &mut builder,
        serializers.1,
    );
    builder
        .schema_builder()
        .data(database)
        .finish()
        .expect("build serializer schema")
}

fn write_rows_serializers<S>(serializer: S) -> (ViewSerializers, ViewSerializers)
where
    S: Serializer<write_rows::ActiveModel> + Clone + 'static,
{
    (
        ViewSerializers::default().serializer::<write_rows::ActiveModel, _>(serializer.clone()),
        ViewSerializers::default().serializer::<write_rows::ActiveModel, _>(serializer),
    )
}

async fn create(
    schema: &async_graphql::dynamic::Schema,
    parent_id: i64,
) -> async_graphql::Response {
    schema
        .execute(format!(
            r#"mutation {{ writeRowsCreateOne(data: {{ parentId: {parent_id}, active: false, revision: 1 }}) {{ id stamp }} }}"#
        ))
        .await
}

async fn stored_rows(schema: &async_graphql::dynamic::Schema) -> serde_json::Value {
    let response = schema
        .execute(r#"query { writeRows { nodes { id stamp revision } } }"#)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    serde_json::to_value(response.data).expect("serialize rows")["writeRows"]["nodes"].clone()
}

#[tokio::test]
async fn create_override_stamps_before_save_and_observes_the_saved_row() {
    let saved_rows = Arc::new(Mutex::new(Vec::new()));
    let schema = schema_with(write_rows_serializers(WriteRowsSerializer {
        saved_rows: saved_rows.clone(),
    }))
    .await;

    let response = create(&schema, 7).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize create");
    assert_eq!(
        data["writeRowsCreateOne"],
        serde_json::json!({ "id": 1, "stamp": "created-by-serializer" }),
        "the stamp set before the default call must be persisted"
    );

    let observed = saved_rows.lock().expect("saved rows poisoned").clone();
    assert_eq!(observed.len(), 1);
    assert_eq!(
        observed[0].id, 1,
        "code after the default call must see the database-assigned id"
    );
    assert_eq!(observed[0].stamp.as_deref(), Some("created-by-serializer"));

    assert_eq!(
        stored_rows(&schema).await,
        serde_json::json!([{ "id": 1, "stamp": "created-by-serializer", "revision": 1 }])
    );
}

#[tokio::test]
async fn update_override_stamps_before_save_and_observes_the_saved_row() {
    let saved_rows = Arc::new(Mutex::new(Vec::new()));
    let schema = schema_with(write_rows_serializers(WriteRowsSerializer {
        saved_rows: saved_rows.clone(),
    }))
    .await;
    assert!(create(&schema, 7).await.errors.is_empty());

    let response = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { revision: 2 }, filter: { id: { eq: 1 } }) { id stamp revision } }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize update");
    assert_eq!(
        data["writeRowsUpdate"],
        serde_json::json!([{ "id": 1, "stamp": "updated-by-serializer", "revision": 2 }])
    );

    let observed = saved_rows.lock().expect("saved rows poisoned").clone();
    assert_eq!(observed.len(), 2, "one create save, one update save");
    assert_eq!(observed[1].stamp.as_deref(), Some("updated-by-serializer"));
    assert_eq!(observed[1].revision, 2);

    assert_eq!(
        stored_rows(&schema).await,
        serde_json::json!([{ "id": 1, "stamp": "updated-by-serializer", "revision": 2 }])
    );
}

#[tokio::test]
async fn validate_rejects_create_and_update_and_rolls_back() {
    let schema = schema_with(write_rows_serializers(WriteRowsSerializer::default())).await;

    let rejected = create(&schema, -3).await;
    assert_eq!(rejected.errors.len(), 1);
    assert!(rejected.errors[0]
        .message
        .contains("parent id must be non-negative"));
    assert_eq!(stored_rows(&schema).await, serde_json::json!([]));

    assert!(create(&schema, 3).await.errors.is_empty());
    let rejected = schema
        .execute(
            r#"mutation { writeRowsUpdate(data: { parentId: -1 }, filter: { id: { eq: 1 } }) { id } }"#,
        )
        .await;
    assert_eq!(rejected.errors.len(), 1);
    assert!(rejected.errors[0]
        .message
        .contains("parent id must be non-negative"));
    assert_eq!(
        stored_rows(&schema).await,
        serde_json::json!([{ "id": 1, "stamp": "created-by-serializer", "revision": 1 }]),
        "the rejected update must roll back"
    );
}

/// A serializer that overrides only validate(): create and update fall back
/// to the trait defaults, which call the callable default unchanged.
#[derive(Clone)]
struct ValidateOnly;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for ValidateOnly {
    fn validate(
        &self,
        row: &mut write_rows::ActiveModel,
        _old_row: Option<&write_rows::Model>,
    ) -> Result<(), String> {
        if matches!(&row.stamp, sea_orm::ActiveValue::Set(Some(stamp)) if stamp == "normalize-me") {
            row.stamp = sea_orm::Set(Some("normalized".to_owned()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn default_slots_persist_the_validated_row_unchanged() {
    let schema = schema_with(write_rows_serializers(ValidateOnly)).await;

    let response = schema
        .execute(
            r#"mutation { writeRowsCreateOne(data: { parentId: 5, active: false, revision: 1, stamp: "normalize-me" }) { id stamp } }"#,
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize create");
    assert_eq!(
        data["writeRowsCreateOne"],
        serde_json::json!({ "id": 1, "stamp": "normalized" }),
        "trait-default create() must persist the row validate() normalized"
    );
}

/// The DRF classic: an override that never calls the default and returns a
/// fabricated success. The guardrail must fail the mutation.
#[derive(Clone)]
struct ForgetsTheDefault;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for ForgetsTheDefault {
    async fn create(
        &self,
        _row: write_rows::ActiveModel,
        _default_create: DefaultCreate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        Ok(write_rows::Model {
            id: 999,
            parent_id: 0,
            active: false,
            revision: 0,
            stamp: None,
        })
    }
}

#[tokio::test]
async fn forgotten_default_call_fails_the_mutation_and_persists_nothing() {
    let schema = schema_with(write_rows_serializers(ForgetsTheDefault)).await;

    let response = create(&schema, 1).await;
    assert_eq!(response.errors.len(), 1);
    let message = &response.errors[0].message;
    assert!(
        message.contains("WriteRows") && message.contains("create()"),
        "the error must name the serializer's entity and slot: {message}"
    );
    assert!(
        message.contains("default_create()"),
        "the error must say what was forgotten: {message}"
    );
    assert_eq!(
        stored_rows(&schema).await,
        serde_json::json!([]),
        "nothing may be persisted when the guardrail trips"
    );
}

/// The explicit escape hatch: deliberately persist nothing and say so.
#[derive(Clone)]
struct SkipsPersistence;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for SkipsPersistence {
    async fn create(
        &self,
        _row: write_rows::ActiveModel,
        default_create: DefaultCreate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        default_create.skip_persistence();
        Ok(write_rows::Model {
            id: 0,
            parent_id: 0,
            active: false,
            revision: 0,
            stamp: Some("deliberately-not-persisted".to_owned()),
        })
    }
}

#[tokio::test]
async fn explicit_skip_persistence_succeeds_and_persists_nothing() {
    let schema = schema_with(write_rows_serializers(SkipsPersistence)).await;

    let response = create(&schema, 1).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize create");
    assert_eq!(
        data["writeRowsCreateOne"]["stamp"],
        "deliberately-not-persisted"
    );
    assert_eq!(
        stored_rows(&schema).await,
        serde_json::json!([]),
        "skip_persistence() must write no row"
    );
}

#[tokio::test]
async fn serializer_registration_does_not_change_sdl() {
    let plain = schema_with((ViewSerializers::default(), ViewSerializers::default()))
        .await
        .sdl();
    let registered = schema_with(write_rows_serializers(WriteRowsSerializer::default()))
        .await
        .sdl();
    assert_eq!(registered, plain);
}
