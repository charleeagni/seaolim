[Back to the README](../README.md) | [API guide](api.md)

# Todo-list walkthrough

This example exposes create, update, and delete for one `todos` entity. It
normalizes titles, prevents completed todos from being reopened, refuses to
delete unfinished work, and prints each committed change.

## 1. Define the SeaORM entity

```rust
pub mod todos {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "todos")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub title: String,
        pub completed: bool,
    }

    impl ActiveModelBehavior for ActiveModel {}
}
```

Seaography derives the query fields and mutation input types from this entity.

## 2. Define the write rules

```rust
use sea_orm::{ActiveValue, DatabaseTransaction};
use seaography::OperationType;
use seaolim::{Serializer, WriteSetEntry};

struct TodoSerializer;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<todos::ActiveModel> for TodoSerializer {
    fn validate(
        &self,
        row: &mut todos::ActiveModel,
        old_row: Option<&todos::Model>,
    ) -> Result<(), String> {
        if let ActiveValue::Set(title) = &mut row.title {
            let normalized = title.trim().to_owned();
            if normalized.is_empty() {
                return Err("title cannot be empty".to_owned());
            }
            *title = normalized;
        }

        if old_row.is_some_and(|old| old.completed)
            && matches!(row.completed, ActiveValue::Set(false))
        {
            return Err("a completed todo cannot be reopened".to_owned());
        }

        Ok(())
    }

    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, todos::ActiveModel>],
    ) -> Result<(), String> {
        let deletes_unfinished_todo = write_set.iter().any(|entry| {
            matches!(
                entry,
                WriteSetEntry::Delete { old_row, .. } if !old_row.completed
            )
        });

        if deletes_unfinished_todo {
            Err("complete a todo before deleting it".to_owned())
        } else {
            Ok(())
        }
    }

    async fn on_commit(&self, action: OperationType, row: &todos::Model) {
        println!("todo {:?}: {}", action, row.id);
    }
}
```

`validate` handles rules that apply to one proposed row. `validate_list` can
tell update and delete apart through `WriteSetEntry`, and it sees every row
matched by one mutation. `on_commit` receives the saved model after the
transaction commits. Replace `println!` with a queue or event publisher in an
application.

## 3. Register the GraphQL fields

```rust
use seaography::{Builder, BuilderContext};
use seaolim::{
    register_hooked_create_one, register_hooked_delete, register_hooked_update,
    ViewSerializers,
};

static CONTEXT: std::sync::LazyLock<BuilderContext> =
    std::sync::LazyLock::new(BuilderContext::default);

let mut builder = Builder::new(&CONTEXT, database.clone());

seaography::register_entity!(builder, todos, mutation: false);
let bindings = || {
    ViewSerializers::default()
        .serializer::<todos::ActiveModel, _>(TodoSerializer)
};
register_hooked_create_one::<todos::Entity, todos::ActiveModel>(
    &mut builder,
    bindings(),
);
register_hooked_update::<todos::Entity, todos::ActiveModel>(&mut builder, bindings());
register_hooked_delete::<todos::Entity, todos::ActiveModel>(&mut builder, bindings());

let schema = builder
    .schema_builder()
    .data(database)
    .finish()?;
```

`mutation: false` prevents Seaography from publishing its complete mutation
bundle. The three Seaolim calls add only the fields used by this API.

## 4. Execute requests with a signal buffer

```rust
use seaography::async_graphql::Request;
use seaolim::SignalBuffer;

async fn execute(
    schema: &seaography::async_graphql::dynamic::Schema,
    query: &str,
) -> seaography::async_graphql::Response {
    schema
        .execute(Request::new(query).data(SignalBuffer::default()))
        .await
}
```

Create a todo:

```graphql
mutation {
  todosCreateOne(data: { title: "  Buy milk  ", completed: false }) {
    id
    title
    completed
  }
}
```

The response contains `title: "Buy milk"` because `validate` amended the row
before persistence.

Complete it:

```graphql
mutation {
  todosUpdate(
    data: { completed: true }
    filter: { id: { eq: 1 } }
  ) {
    id
    completed
  }
}
```

Trying to set `completed` back to `false` returns `"a completed todo cannot be
reopened"` and rolls back the update.

Delete it after completion:

```graphql
mutation {
  todosDelete(filter: { id: { eq: 1 } })
}
```

The same delete fails while the todo is unfinished. After a successful create,
update, or delete, `on_commit` prints the operation and todo ID.

## Next steps

- Add an `entity_filter` in Seaography's `LifecycleHooksInterface` to scope
  every operation to a user or workspace. Hooked create checks the inserted row
  against the create filter before commit.
- Implement `Serializer::create` or `Serializer::update` when persistence needs
  code around the default insert or update.
- Use `register_restricted_model_set_mutation` for a custom field such as
  `reorderTodos(ids: [ID!]!)` that writes several todos in one transaction.

See the [API guide](api.md) for those interfaces and their exact hook coverage.

[Back to the README](../README.md)
