# CODING-1259: View-scoped serializer registry and binding builder

Ticket: CODING-1259. Parent story: CODING-1256.
Blocked by: CODING-1257 (amended spec), CODING-1258 (generated-path decision).
Blocks: CODING-1260, CODING-1261, CODING-1262.

Rewrites the registry half of `src/serializer.rs` (lines 296-385 today). The
`Serializer` trait itself, `WriteSetEntry`, `DefaultCreate`/`DefaultUpdate`,
and `DefaultCallState` (lines 1-291) are untouched — CDN-5 changes serializer
*selection*, not serializer *shape*.

## New types

### `ViewId`

```rust
/// Identity of one registered mutation view: the GraphQL field name, made
/// opaque. Created only by registrars; applications never construct one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ViewId(Arc<str>);
```

- Derived from the registered field name (`RestrictedMutationField::name`,
  `ActionField::name`, or the upstream type-name helpers the hooked builders
  already call, e.g. `EntityCreateOneMutationBuilder::type_name::<T>()` at
  src/hooked_create_one_mutation.rs:57). Field names are unique within a
  GraphQL schema, so no synthetic counter is needed, and the id is legible in
  error messages and buffer debugging.
- `pub(crate)`. Nothing application-facing needs it; the binding table is the
  public surface.

### `ViewSerializers` — the per-view binding table

Replaces the global `Serializers` registry. Same type-erasure mechanics as
today (src/serializer.rs:298-330): `HashMap<TypeId, Box<dyn Any + Send +
Sync>>` where the box holds `Box<dyn Serializer<A>>`.

```rust
#[derive(Default)]
pub struct ViewSerializers {
    by_active_model: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl ViewSerializers {
    /// Bind `serializer` for the model whose ActiveModel is `A`, within the
    /// view this table is passed to. A later binding for the same model in
    /// the same table replaces the earlier one: one serializer per
    /// (view, model) pair, never a composition.
    pub fn serializer<A, S>(mut self, serializer: S) -> Self
    where
        A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
        ModelOf<A>: IntoActiveModel<A> + Sync,
        S: Serializer<A> + 'static,
    { /* same insert as today's Serializers::register */ }

    pub(crate) fn get<A>(&self) -> Option<&dyn Serializer<A>>
    { /* same downcast as today's Serializers::get */ }

    pub(crate) fn is_empty(&self) -> bool { self.by_active_model.is_empty() }
}
```

## Registration form: pass the table in, don't return a builder

The CDN-5 spec offered two API shapes. Chosen: **each registrar takes a
`ViewSerializers` argument**, moved in, wrapped in `Arc` internally, captured
by the resolver closure. Rejected: returning a post-registration builder
handle (`register(...).serializer::<A,_>(...)`) — the resolver closure is
constructed inside the register call, so a post-hoc handle forces
`Arc<Mutex<..>>` shared mutability for no gain. Fluency lives on the table:

```rust
register_restricted_model_mutation(
    builder,
    RestrictedMutationField::new("updateWorkItem", OperationType::Update),
    UpdateWorkItem,
    ViewSerializers::default().serializer::<issue::ActiveModel, _>(WorkItemUpdateSerializer),
);

register_action(
    builder,
    ActionField::new("launchAgent", OperationType::Create),
    LaunchAgent,
    ViewSerializers::default()
        .serializer::<agent_run::ActiveModel, _>(AgentRunLaunchSerializer)
        .serializer::<session::ActiveModel, _>(SessionLaunchSerializer),
);
```

A view with no serializers passes `ViewSerializers::default()`. The exact
per-registrar signatures are enumerated in CODING-1260.

## Lookup helpers: context lookup becomes bindings lookup

Delete `serializer_for` (src/serializer.rs:333-341) — there is no request
datum to consult anymore. Call sites receive `&ViewSerializers` (from the
closure's captured `Arc`) and call `.get::<A>()` directly.

`capture_on_commit_row` and `deliver_on_commit` (src/serializer.rs:348-385)
change signature: both gain `bindings: &ViewSerializers` and `view: &ViewId`.
Capture is skipped when `bindings.get::<A>()` is `None` (as today); delivery
resolves the serializer from `bindings`, and both pass `view` to the
`SignalBuffer` calls (CODING-1261's keying).

`run_write_set_rules` (src/write_set_hooks.rs:176-216) gains the same
`bindings`/`view` parameters: `validate_list` resolves via `bindings.get::<A>()`
instead of `serializer_for::<A>(ctx)` (line 193), and the
`refresh_write_set_rows`/`discard_write_set_rows` calls (lines 208, 212)
forward `view`.

## Removal of the global registry

- `Serializers` (struct, `register`, `get`) — deleted.
- `pub use serializer::{ ... Serializers ... }` in src/lib.rs:72 — updated to
  export `ViewSerializers` instead.
- Doc comments in src/serializer.rs (module header lines 1-25, trait docs)
  rewritten: registration is per view, "schema data" language removed; the
  SDL-invariance sentence stays true and stays.
- src/lib.rs module header (lines 7-15) updated: the serializer is bound per
  view; the four internal declaration sites remain internal.

## Behavior guarantees this ticket must preserve

- SDL byte parity: bindings never touch the schema; `tests/hooked_mutations.rs`
  and the restricted parity tests must pass unmodified (their registration
  calls gain a `ViewSerializers::default()` argument only).
- Missing binding = plain write path — the same arm the builders already have
  for `serializer: None` (e.g. src/hooked_create_one_mutation.rs:155,
  src/hooked_update_mutation.rs:197). No new failure mode.
- The forgotten-default guardrail, escape hatches, and `DefaultCallState`
  behavior are untouched.

## Out of scope here

Threading the new parameters through the five registrars (CODING-1260), the
buffer keying (CODING-1261), ActionContext (CODING-1262). This ticket lands
the types, the lookup-helper signatures, and the lib.rs surface; it may land
with the registrars temporarily passing a locally constructed
`ViewSerializers::default()` if a split landing keeps compilation green, but
one PR covering 1259+1260 is acceptable if smaller churn.

## Acceptance

- `Serializers` is gone from the public API; `ViewSerializers` and its
  `serializer::<A, _>()` builder exist with the bounds above.
- `cargo build` and the full existing test suite pass with every test
  registration migrated mechanically (`ViewSerializers::default()` or a
  direct binding replacing the old `.data(Serializers::...)` request datum).
- No SDL diff in any parity test.
