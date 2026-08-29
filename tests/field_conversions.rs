//! The per-column conversion guarantee: seaolim's serializer-driven write
//! path does not fork Seaography's codec layer. A column's
//! `input_conversion` is applied before any serializer slot sees the row,
//! and its `output_conversion` formats the value the mutation returns —
//! `TypesMapConfig` remains the machinery underneath, seaolim only drives
//! it.

mod common;

use std::sync::{Arc, LazyLock, Mutex};

use common::probes;
use sea_orm::EntityTrait;
use seaography::{
    async_graphql::dynamic::FieldValue, Builder, BuilderContext, ColumnOptions, EntityColumnId,
    OperationType, SeaographyError,
};
use seaolim::{register_hooked_create_one, Serializer, Serializers, SignalBuffer};

/// Suffixes `::in` on the way into the database and `::out` on the way back
/// to GraphQL, so each direction's application is visible in isolation.
static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let mut options = ColumnOptions::default();
    options.input_conversion = Some(Arc::new(|value| {
        let value = value
            .string()
            .map_err(SeaographyError::AsyncGraphQLError)?;
        Ok(sea_orm::Value::from(format!("{value}::in")))
    }));
    options.output_conversion = Some(Arc::new(|value| {
        let sea_orm::Value::String(Some(value)) = value else {
            return Err(seaography::async_graphql::Error::new("expected a string"));
        };
        Ok(Some(FieldValue::value(format!("{value}::out"))))
    }));
    let mut context = BuilderContext::default();
    context.types.column_options.insert(
        EntityColumnId::of::<probes::Entity>(&probes::Column::Value),
        options,
    );
    context
});

/// Observes what the serializer slots see, to pin where each conversion
/// runs relative to them.
#[derive(Default)]
struct ObserveConversions {
    validated: Arc<Mutex<Vec<String>>>,
    committed: Arc<Mutex<Vec<String>>>,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<probes::ActiveModel> for ObserveConversions {
    fn validate(
        &self,
        row: &mut probes::ActiveModel,
        _old_row: Option<&probes::Model>,
    ) -> Result<(), String> {
        if let sea_orm::ActiveValue::Set(value) = &row.value {
            self.validated
                .lock()
                .expect("validated poisoned")
                .push(value.clone());
        }
        Ok(())
    }

    async fn on_commit(&self, _action: OperationType, row: &probes::Model) {
        self.committed
            .lock()
            .expect("committed poisoned")
            .push(row.value.clone());
    }
}

#[tokio::test]
async fn input_and_output_conversions_are_honored_on_the_serializer_write_path() {
    let serializer = ObserveConversions::default();
    let validated = serializer.validated.clone();
    let committed = serializer.committed.clone();

    let database = common::database_with_probes().await;
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, probes, mutation: false);
    register_hooked_create_one::<probes::Entity, probes::ActiveModel>(&mut builder);
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .data(Serializers::default().register::<probes::ActiveModel, _>(serializer))
        .finish()
        .expect("build conversion schema");

    let response = schema
        .execute(
            seaography::async_graphql::Request::new(
                r#"mutation { probesCreateOne(data: { value: "hello" }) { value } }"#,
            )
            .data(SignalBuffer::default()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let data = serde_json::to_value(response.data).expect("serialize create");
    assert_eq!(
        data["probesCreateOne"]["value"], "hello::in::out",
        "the response must pass through output_conversion"
    );

    let stored = probes::Entity::find()
        .all(&database)
        .await
        .expect("read probe rows");
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].value, "hello::in",
        "the database must hold the input_conversion result, unformatted"
    );

    assert_eq!(
        *validated.lock().expect("validated poisoned"),
        vec!["hello::in".to_owned()],
        "validate() must see the row after input_conversion"
    );
    assert_eq!(
        *committed.lock().expect("committed poisoned"),
        vec!["hello::in".to_owned()],
        "on_commit() must carry the row as persisted, not as formatted"
    );
}
