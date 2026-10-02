# CDN-5: View-scoped serializers

## Status

Implemented in commit `29f2417` ("Add CDN-5 view-scoped serializers").

This specification replaces CDN-4's one-serializer-per-entity rule. The
code, `CONTEXT.md`, API guide, and examples use view-scoped bindings. See
[ADR 0004](../adr/0004-serializer-selection-is-view-scoped-and-breaking.md)
for the accepted selection and compatibility decisions and the
[API migration table](../api.md#cdn-4-to-cdn-5-registration-migration) for
current registrar signatures.

## Decision

Bind serializers to a view and model pair instead of registering one global
serializer for each model.

In this specification:

- A **view** is one registered GraphQL mutation field. Generated, hooked,
  restricted, set, and action mutations are all views.
- A **model** is one SeaORM entity identified by its `ActiveModel` type.
- A **serializer binding** selects exactly one serializer for one `(view,
  model)` pair.

The relationship is many-to-many across the schema:

- one view may bind serializers for several models;
- one serializer may be reused by several views;
- one `(view, model)` pair resolves to at most one serializer at runtime.

Do not key the binding by `OperationType`. Two update views for the same model
may expose different fields and enforce different rules. The GraphQL field,
not merely Create, Update, or Delete, identifies the view.

## Why change CDN-4

CDN-4 mapped `ActiveModel TypeId -> Serializer` and replaced a previous
registration for the same model. This is stricter than Django REST Framework.
DRF chooses a serializer for a view or ViewSet action, and the same model may
have separate read, create, update, and custom-action serializers.

Ticketry already follows that DRF pattern. WorkItem has separate read, create,
patch, filter, batch, and reorder serializers. Flattening those contracts into
one model serializer would combine unrelated input rules and make every
mutation aware of every other mutation.

View-scoped binding keeps each public field's contract local while allowing
shared serializers where the behavior is genuinely the same.

## Intended application structure

```text
work_item/
  views/
    create/
      mod.rs
      serializer.rs
    update/
      mod.rs
      serializer.rs
    delete/
      mod.rs
      serializer.rs
    reorder/
      mod.rs
      serializer.rs
  serializers/
    shared_write_rules.rs
```

Each view declares its arguments, implementation, and serializer bindings in
one directory. Shared rules or a reusable serializer may live under
`serializers/`, but reuse is explicit at each view registration.

## Registration API

Each registrar takes a `ViewSerializers` table, making serializer ownership
visible where the view is registered.

A one-model view binds its serializer at registration:

```rust,ignore
register_restricted_model_mutation(
    builder,
    RestrictedMutationField::new("updateWorkItem", OperationType::Update),
    UpdateWorkItem,
    ViewSerializers::default()
        .serializer::<issue::ActiveModel, _>(WorkItemUpdateSerializer),
);
```

An action that writes several models binds one serializer per
model:

```rust,ignore
register_action(
    builder,
    ActionField::new("launchAgent", OperationType::Create),
    LaunchAgent,
    ViewSerializers::default()
        .serializer::<agent_run::ActiveModel, _>(AgentRunLaunchSerializer)
        .serializer::<session::ActiveModel, _>(SessionLaunchSerializer),
);
```

Generated, hooked, restricted, set, and action registrations all take explicit
bindings. Pass `ViewSerializers::default()` for the plain write path.

## Runtime model

The former model-only registry has been removed. Lookup uses both view
identity and model identity:

```text
ViewId -> ActiveModel TypeId -> erased Serializer
```

View identity is static at registration. Each registrar already constructs a
resolver closure with `Field::new(name, ..., move |ctx| ...)`; that closure
captures its own `ViewId` and `Arc<ViewSerializers>` binding table. The write
path receives both values directly from its resolver closure.

There is no ambient active-view state, request datum, task-local, or
`CurrentView` type. Concurrent requests and concurrent fields cannot overwrite
one another's view identity because each registered resolver owns its value.
The identifier comes from registration, never from `OperationType`.

`CurrentAction` remains unchanged. Serializer slots receive no resolver
context, so actions use it to expose the driving action to application code.
That concern is separate from serializer selection and does not make
`CurrentAction` a model for view identity.

## Generated mutation views

Seaography's upstream resolvers do not consult seaolim serializers.
`register_generated_mutations` therefore chooses the resolver path according
to the view's bindings.

Generated views remain bindable. A generated field with no bindings keeps its
upstream resolver unchanged. A generated field with bindings uses seaolim's
SDL-identical hooked builder. Create-one, update, and delete reuse the existing
hooked builders and their exact `Field` construction. Create-batch uses
`HookedCreateBatchMutationBuilder`; the upstream resolver already performs
ordered per-row inserts in one transaction, so the hooked builder can add the
serializer lifecycle without changing the GraphQL result shape or order.

The create-batch builder shipped with CDN-5. Bound create-batch fields run the
serializer lifecycle rather than silently continuing through the upstream
resolver.

This swap preserves the generated bundle's SDL. The existing hooked builders
derive names and argument types from the corresponding upstream builders, and
the batch builder does the same. Required test 8 covers lookup behavior
through the bound generated path. The SDL parity test compares bound and
binding-free generated registration.

## Serializer execution

After selection, the existing lifecycle remains:

```text
guards and filters
-> serializer validate per row
-> serializer validate_list once
-> serializer create or update per row
-> commit
-> serializer on_commit per row
```

The selected serializer must stay attached to the write through capture and
post-commit delivery. A row captured under one view must never be delivered to
another view's serializer.

Before CDN-5, `SignalBuffer` keyed buffered rows by entity name alone. That let
two views writing the same entity in one request drain each other's rows. Each
buffered row now retains its originating `ViewId`, and `capture`,
`refresh`, `discard`, and `drain` all take and match the `(view, entity)` pair.
`docs/specs/cdn-5/CODING-1261-signal-buffer-rekey.md` contains the full design.

Actions may save several model types. `ActionContext::get_serializer` and
`get_serializer_for` must resolve against the action view's bindings.

## Shared model rules

View-scoped serializers create a risk that two views enforce the same model
rule differently. Do not solve this with an implicit serializer chain.

Shared invariants should be ordinary typed functions or a reusable serializer
that each view binds explicitly. There is still exactly one serializer for a
given `(view, model)` pair.

## Migration

This is a breaking change. Every write view that needs serializers binds them
at registration. The global `Serializers` schema datum,
`Serializers::register`, and the `ctx.data_opt::<Serializers>()` lookup are
removed rather than deprecated.

A `(view, model)` pair with no binding uses the plain write path. This matches
CDN-4's behavior for an entity with no registered serializer. Missing bindings
never fall back to a serializer registered for another view.

The crate has no CDN-4 adoption burden yet because CDN-4 landed in the same
work effort. A transitional fallback would add a second selection rule that
would need its own documentation, tests, and later removal, so there is no
fallback period.

## Scope boundary

This specification changes write-lifecycle selection. It does not yet make Seaolim
serializers equivalent to all DRF serializers.

Seaography still owns generated GraphQL input and output types, column codecs,
and relation fields. View arguments still declare restricted and action input
shapes. Do not claim that a view-scoped serializer controls representation
unless separate work adds that capability.

## Required tests

1. Two views writing the same model, including in concurrent requests, use
   their own bound serializers without leakage. There is no ambient active-view
   identity to observe.
2. One serializer type can be bound to two views.
3. One action can bind and use serializers for two model types.
4. A view with no binding persists through the plain write path and never uses
   another view's serializer.
5. `validate`, `validate_list`, `create`, `update`, and `on_commit` all use the
   serializer selected for the originating view.
6. A rolled-back mutation never reaches any serializer's `on_commit`.
7. Existing SDL parity tests remain byte-identical.
8. Generated registrations implement the decision from CODING-1258. Hooked,
   restricted one-row, restricted set, and action paths all follow the same
   lookup rule.

## Implementation areas

- `src/serializer.rs`: view-scoped registry and lookup.
- Hooked mutation builders: capture the registered view and its bindings in
  each resolver closure, then select the bound serializer.
- Restricted mutation builders: capture the declared field identity and its
  bindings in each resolver closure, then carry both through the lifecycle.
- `src/action.rs` and `src/action_context.rs`: resolve every stage against the
  action's serializer bindings.
- `src/signals.rs`: retain the originating view through post-commit delivery.
- `src/generated_mutations.rs` and `src/hooked_create_batch_mutation.rs`: keep
  binding-free fields upstream and swap bound fields to SDL-identical hooked
  resolvers.
- `CONTEXT.md`, CDN-4, API docs, examples, and migration tables: document
  view-scoped bindings and the breaking registration migration.

## Definition of done

An application can give the same model different serializers in two mutation
views, reuse one serializer in several views, and bind serializers for several
models in one action. Every serializer-aware mutation path uses the same
selection rule. The generated-registration path follows CODING-1258's explicit
decision. Transaction and post-commit behavior remain intact, and the GraphQL
SDL stays unchanged.
