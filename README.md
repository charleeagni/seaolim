# Seaolim

Seaolim adds transactional write hooks and selective mutation registration to
[Seaography](https://github.com/SeaQL/seaography). It keeps Seaography's
generated GraphQL field names and types.

Seaolim is useful when a generated mutation needs application rules that
Seaography 2.0.0-rc.9 does not provide. A serializer can validate one row,
validate a mutation's complete write set, wrap create or update persistence,
and observe the persisted row after commit. Separate registrars let an entity
publish only the mutations it supports.

## Choose a mutation path

| Path | Use it when |
| --- | --- |
| Generated | Seaography's original resolver already has the behavior you need. |
| Hooked | You want the original GraphQL field with Seaolim's transaction and serializer hooks. |
| Restricted | You need a custom flat mutation field with a single prepared write, while Seaolim owns the transaction and persistence. |
| Action | You need a custom command — several independently committed writes, possibly with an external side effect between them. |

Seaolim does not replace reads, relations, filters, pagination, guards, or
column codecs.

## Bind serializers to views

Each registrar receives a `ViewSerializers` table. The binding belongs to that
GraphQL mutation field, so two views over the same model can enforce different
rules.

```rust
use seaolim::{register_hooked_update, ViewSerializers};

register_hooked_update::<todos::Entity, todos::ActiveModel>(
    &mut builder,
    ViewSerializers::default()
        .serializer::<todos::ActiveModel, _>(UpdateTodoSerializer),
);
```

Pass `ViewSerializers::default()` when a view needs the plain write path. Do
not put serializer bindings in schema or request data. An unbound view never
falls back to a serializer attached to another view.

## Actions: the supported custom-command path

A command that does not fit one generated or restricted write — validate,
create a durable row, commit, call an external system, then settle the
outcome — is an **action** (`register_action`): one application-authored
async function, analogous to a DRF `ViewSet` custom action. The function
receives an `ActionContext` (`get_object`, `get_serializer`,
`get_serializer_for`) and never a SeaORM connection; each `save()` is one
independently committed stage that runs the entity's full serializer
lifecycle, and `CurrentAction` carries the action's name to guards and
serializer slots. Serializers own the data rules on every path — generated,
hooked, restricted, or action.

`RestrictedModelMutation` remains the right tool for a single prepared
write. Application code that needs several committed stages should migrate
to an action instead of authoring a raw resolver.

The runnable reference is [`examples/agent_runs`](examples/agent_runs/README.md)
(`cargo run --example agent_runs`): a two-stage launch command with a fake
tmux launcher, a lifecycle diagram, and a Django/DRF mapping table. Note its
caveat: committing the row before the external call buys auditability and
per-execution at-most-once, **not** retry idempotency — a client retry
creates a second row and a second external session.

## Documentation

- [API guide](docs/api.md) lists every public type and function, explains when
  each hook runs, and compares the mutation paths.
- [Todo-list walkthrough](docs/todo-list.md) builds one entity from its
  serializer through GraphQL execution.
- [Seaography and DRF parity](docs/seaography-drf-parity.md) records the gaps
  that motivated the library.
- [ADR 0001](docs/adr/0001-hook-composition-strategy.md) records the transaction
  and hook-composition decisions.
- [Serializer lifecycle specification](docs/specs/CDN-4-serializers.md) defines
  the slots and persistence guardrails. [CDN-5](docs/specs/CDN-5-view-scoped-serializers.md)
  defines view-scoped selection.
- [Actions specification](docs/specs/CDN-3-custom-command-actions.md) defines
  the action registrar, `ActionContext`, and the staged-commit contract.
- [agent_runs example](examples/agent_runs/README.md) is the runnable
  reference action, with the Django/DRF mapping table.
- [ADR 0004](docs/adr/0004-serializer-selection-is-view-scoped-and-breaking.md)
  records the breaking view-scoped binding decision.

The tests are executable examples. Start with
[`tests/serializers.rs`](tests/serializers.rs),
[`tests/list_validate.rs`](tests/list_validate.rs), and
[`tests/on_commit.rs`](tests/on_commit.rs).

## Compatibility

Seaolim 0.1.0 pins `seaography = 2.0.0-rc.9`, `sea-orm = 2.0.1`, and Rust
1.95.0. SDL parity tests compare the hooked fields with Seaography's generated
fields.

Hooked updates and deletes persist matched rows one at a time. A mutation that
matches `n` rows issues `n` write statements inside one transaction.
