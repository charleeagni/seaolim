[Back to the README](../README.md)

# API guide

Seaolim has three mutation paths. Generated mutations call Seaography's
original resolvers. Hooked mutations preserve those GraphQL fields but add
Seaolim's serializer lifecycle. Restricted mutations create a custom GraphQL
field while the library owns its resolver and transaction.

Register the entity with `mutation: false` before using any Seaolim registrar:

```rust
seaography::register_entity!(builder, todos, mutation: false);
```

## Public API map

| Area | Exports |
| --- | --- |
| Generated fields | `GeneratedMutations`, `register_generated_mutations` |
| Hooked fields | `register_hooked_create_one`, `register_hooked_update`, `register_hooked_delete` |
| Entity rules | `Serializer`, `Serializers`, `WriteSetEntry`, `DefaultCreate`, `DefaultUpdate`, `SignalBuffer` |
| One-row restricted fields | `RestrictedModelMutation`, `RestrictedMutationField`, `ModelWrite`, `PreparedModelWrite`, `WritePermit`, `register_restricted_model_mutation` |
| Set restricted fields | `RestrictedModelSetMutation`, `ModelSetWrite`, `PreparedModelSet`, `register_restricted_model_set_mutation` |
| Dynamic field helpers | `string_argument`, `id_argument`, `mutation_error`, `ErrorExtension`, `error_keys` |

The hooked mutation modules also expose low-level builder types. The sections
below cover every item in this map and those builders.

## Behavior by mutation path

| Behavior | Generated | Hooked | Restricted one | Restricted set |
| --- | --- | --- | --- | --- |
| Seaography entity guard | Yes | Yes | Yes, unless `hook_owns_authorization()` is set | Yes, unless `hook_owns_authorization()` is set |
| Seaography field guards | Seaography's original behavior | Create and update fields | No | No |
| Seaography `before_active_model_save` | Seaography default behavior | Yes, per row | Yes, per row | Yes, per row |
| `Serializer::validate` | No | Yes, per row | No | No |
| `Serializer::validate_list` | No | Yes, once | No | Yes, once |
| `Serializer::create` and `update` | No | Yes | No | No |
| Create `entity_filter` check | Seaography default behavior | Yes | Yes | Yes |
| `Serializer::on_commit` | No | Yes | Yes | Yes |
| Library-owned transaction | Seaography default behavior | Yes | Yes | Yes |

"Restricted one" and "restricted set" refer to the registrars described in
[Restricted mutation fields](#restricted-mutation-fields).

## Generated mutations

`register_generated_mutations` publishes selected fields from Seaography's
original mutation bundle. It does not add serializer behavior.

```rust
use seaolim::{register_generated_mutations, GeneratedMutations};

register_generated_mutations::<todos::Entity, todos::ActiveModel>(
    &mut builder,
    GeneratedMutations {
        create_one: true,
        create_batch: true,
        update: false,
        delete: false,
    },
);
```

`GeneratedMutations::CREATE_ONE` selects only create-one.
`GeneratedMutations::ALL` selects the complete upstream bundle. The four
public boolean fields support every other combination.

## Hooked mutations

These registrars replace one generated field with an SDL-identical resolver:

```rust
use seaolim::{
    register_hooked_create_one, register_hooked_delete, register_hooked_update,
};

register_hooked_create_one::<todos::Entity, todos::ActiveModel>(&mut builder);
register_hooked_update::<todos::Entity, todos::ActiveModel>(&mut builder);
register_hooked_delete::<todos::Entity, todos::ActiveModel>(&mut builder);
```

`register_hooked_create_one` inserts one row in a transaction, runs the
serializer, then checks the persisted row against
`entity_filter(OperationType::Create)`. A row outside the filter rolls back.

`register_hooked_update` fetches every matching row through the update entity
filter, folds the patch into each `ActiveModel`, runs the serializer over the
complete set, and updates each row in the transaction.

`register_hooked_delete` fetches every matching row through the delete entity
filter, validates the complete set, and deletes each row in the transaction.
Delete persistence has no serializer override.

Seaolim also exposes low-level `HookedCreateOneMutationBuilder`,
`HookedUpdateMutationBuilder`, and `HookedDeleteMutationBuilder` types in their
respective modules. Their `to_field` methods return an async-graphql dynamic
`Field`. The registration functions are the normal entry points because they
also add the required input and output types.

There is no hooked create-batch registrar. `create_batch: true` selects
Seaography's original create-batch resolver, which does not run a `Serializer`.

## Serializers

Implement `Serializer<ActiveModel>` once per entity. Every method has a default,
so an empty implementation accepts rows and uses normal persistence.

| Method | Timing | Purpose |
| --- | --- | --- |
| `validate` | Once per row before set validation | Amend or reject a proposed create, update, or delete row. `old_row` is `None` on create and present on update and delete. |
| `validate_list` | Once after every `validate`, before persistence | Query through the open transaction and amend or reject the complete write set. |
| `create` | Once per create, before commit | Wrap or replace the standard insert. |
| `update` | Once per updated row, before commit | Wrap or replace the standard update. |
| `on_commit` | Once per persisted row after commit | Send notifications or update external state. It cannot reject the write. |

`validate` does not receive an `OperationType`. Use the `WriteSetEntry` variant
inside `validate_list` when a rule must distinguish update from delete.

The hooked order is:

```text
entity and field guards
-> Seaography before_active_model_save for each row
-> Serializer::validate for each row
-> Serializer::validate_list once
-> Serializer::create or Serializer::update for each row
-> create entity_filter check
-> commit
-> Seaography entity_watch
-> Serializer::on_commit for each row
```

### Registering serializers

`Serializers` maps each SeaORM `ActiveModel` type to one serializer. A later
registration for the same `ActiveModel` replaces the earlier one.

```rust
use seaolim::Serializers;

let serializers = Serializers::default()
    .register::<todos::ActiveModel, _>(TodoSerializer)
    .register::<lists::ActiveModel, _>(ListSerializer);

let schema = builder
    .schema_builder()
    .data(database)
    .data(serializers)
    .finish()?;
```

### Persistence handles

An overridden `create` receives `DefaultCreate`. An overridden `update`
receives `DefaultUpdate`. Each handle is consumed by one of these methods:

| Method | Result |
| --- | --- |
| `call(row).await` | Runs Seaolim's standard insert or update in the open transaction. |
| `declare_persisted()` | Records that the override persisted the row itself. |
| `skip_persistence()` | Records that the override intentionally wrote nothing. |

Returning success without consuming the handle fails the mutation and rolls
back the transaction.

### Write sets

`WriteSetEntry` has three variants:

```rust
WriteSetEntry::Create { row }
WriteSetEntry::Update { old_row, row }
WriteSetEntry::Delete { old_row, row }
```

`row_mut()` returns the mutable `ActiveModel` for any variant. `old_row()`
returns the fetched model for update and delete, or `None` for create.

### Post-commit delivery

`on_commit` requires a fresh `SignalBuffer` in every GraphQL request that
needs delivery:

```rust
use seaography::async_graphql::Request;
use seaolim::SignalBuffer;

let response = schema
    .execute(Request::new(query).data(SignalBuffer::default()))
    .await;
```

Without the buffer, the mutation still runs but `on_commit` does not fire.
Rows from rolled-back mutations are discarded.

## Restricted mutation fields

Use restricted fields when the GraphQL contract cannot use Seaography's
generated mutation shape.

### One-row fields

Implement `RestrictedModelMutation::prepare`, then call
`register_restricted_model_mutation`. `prepare` runs inside the transaction and
returns `PreparedModelWrite::new(write, permit)`.

`ModelWrite` describes the work:

| Variant | Meaning |
| --- | --- |
| `Insert(active_model)` | Insert one row. |
| `Update(active_model)` | Update one row. |
| `Delete { model, active_model }` | Delete the row and retain its old model for the result and commit hook. |
| `Noop` | Commit no row. |

### Set fields

Implement `RestrictedModelSetMutation::prepare`, then call
`register_restricted_model_set_mutation`. Return a `PreparedModelSet` whose
`writes` use `ModelSetWrite::Insert`, `Update`, or `Delete`. Vector order is
both persistence order and result order.

The set registrar calls `Serializer::validate_list` over all prepared rows.
It returns a non-null list of entity objects unless the declaration uses
`returns_boolean()`.

### Field declarations

`RestrictedMutationField::new(name, action)` starts a declaration. Its builder
methods are:

| Method | Effect |
| --- | --- |
| `argument(input_value)` | Adds a GraphQL argument. Call it more than once for several arguments. |
| `nullable()` | Makes a one-row entity result nullable. It does not affect set results. |
| `returns_boolean()` | Returns whether any row was affected instead of returning rows. |
| `hook_owns_authorization()` | Skips Seaography's entity guard because `prepare` performs authorization. |

The declaration fields are public for direct construction. The builder methods
set `name`, `action`, `nullable`, `arguments`, `hook_owns_authorization`, and
`returns_boolean`.

`WritePermit` keeps an application lock or capability alive through commit.
The unit type `()` is a permit when no lock is needed. Implement
`WritePermit::committed` to run cleanup after a successful commit. Dropping the
permit handles failure cleanup.

`mutation_error(message)` creates an async-graphql error for `prepare` and
action code. Chain `.extension(key, value)` (the `ErrorExtension` trait, in
scope via `use seaolim::ErrorExtension`) to attach structured data the client
can match on:

```rust
use seaolim::{error_keys, mutation_error, ErrorExtension};

mutation_error("outcome update failed")
    .extension(error_keys::AGENT_RUN_ID, run_id)
```

The extension keys are stable public strings, pinned by tests in
`tests/mutation_errors.rs`:

| Key | Constant | Meaning |
| --- | --- | --- |
| `agent_run_id` | `error_keys::AGENT_RUN_ID` | The durable row ID an action committed before a later stage failed to settle its outcome (ADR 0002). Operators reconcile by this ID. |
| `field` | `error_keys::FIELD` | The input value a validation error concerns. One tag naming one argument or column; setting it again overwrites — nothing accumulates. |

Seaolim mutations return entities directly. The `payload`/`userErrors`
result-wrapper pattern is rejected: errors are GraphQL errors, and anything
machine-readable rides `extensions` under the keys above, never a
success-shaped result object.

`string_argument(name)` and `id_argument(name)` create non-null `String!` and
`ID!` dynamic arguments.

## Failure and performance notes

- A serializer rejection becomes one entity-level GraphQL error. Seaolim does
  not attach field paths to validation errors; application code that knows the
  offending input may tag it with `.extension(error_keys::FIELD, ...)`.
- Hooked update and delete issue one write statement per matched row. All rows
  remain in one transaction.
- `on_commit` runs after the database commit and cannot roll it back.
- A dependency upgrade requires an SDL parity run and a review of Seaography's
  mutation resolver changes.

[Back to the README](../README.md)
