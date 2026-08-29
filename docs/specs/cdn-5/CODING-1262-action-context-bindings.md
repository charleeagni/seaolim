# CODING-1262: Resolve ActionContext serializers against the action's bindings

Ticket: CODING-1262. Parent story: CODING-1256.
Blocked by: CODING-1259. Blocks: CODING-1263.

Actions are the one multi-model view: `LaunchAgent` may bind one serializer
for `agent_run::ActiveModel` and another for `session::ActiveModel`, and each
`BoundSerializer::save` stage must resolve against the *action's* table —
never a global one (which CODING-1259 deletes) and never another view's.

## Carrying the bindings

`register_action` (src/action.rs:130-177) gains the `serializers:
ViewSerializers` parameter (signature in CODING-1260) and builds:

```rust
let view = ViewId::from(field.name.as_str());
let serializers = Arc::new(serializers);
```

Both are captured by the field closure and passed into the context
constructor (src/action.rs:168):

```rust
let mut action_ctx = ActionContext::new(&ctx, context, view.clone(), serializers.clone());
```

`ActionContext` (src/action_context.rs:44-48) stores them; `get_serializer`
and `get_serializer_for` (lines 142-175) copy them into the returned
`BoundSerializer` alongside the existing `resolver`/`context`/`write` fields.

`CurrentAction` (src/action.rs:28-56) is unchanged — it serves application
code inside serializer slots; the `ViewId` serves library selection. They
happen to hold the same string for actions; do not merge them.

## BoundSerializer::save changes

In `save` (src/action_context.rs:204-356), three call sites change:

- Line 246 `serializer_for::<A>(resolver)` → `self.serializers.get::<A>()`.
- Line 294 `run_write_set_rules::<A::Entity, A>(...)` gains
  `&self.serializers, &self.view` (per CODING-1259/1260), so a stage's
  `validate_list` runs the serializer bound *by this action* for `A`.
- Line 346 `capture_on_commit_row::<A>` and line 354 `deliver_on_commit::<A>`
  gain `&self.serializers, &self.view`; the discard span at line 245 gains
  `&self.view`.

Everything else in `save` — guards, patch folding, the forgotten-default
guardrail, create-filter enforcement, the short library-owned transaction
per stage (ADR 0002) — is untouched.

## Semantics to pin in doc comments

- **Missing binding**: `get_serializer::<A>` on a model the action never
  bound still returns a working `BoundSerializer`; `save` takes the plain
  persistence arm (src/action_context.rs:319, 332), runs no `validate` /
  `validate_list` / `on_commit`. Same rule as every other view (amended spec,
  amendment 4). The CDN-3 docs already promise "entities without one keep
  the plain write path"; restate it as "models this action has not bound".
- **Stage isolation across model types**: each `save` is one stage on one
  model type; a two-model action runs two stages, each resolving its own
  binding. Delivery drains per (view, entity), so `AgentRun` rows reach
  `AgentRunLaunchSerializer::on_commit` and `Session` rows reach
  `SessionLaunchSerializer::on_commit`, both under the same `ViewId`.
- **`ctx.data::<D>()` blocklist** (src/action_context.rs:78-88): add
  `ViewSerializers` to the types the escape hatch refuses, alongside
  `DatabaseConnection`/`DatabaseTransaction`? No — `ViewSerializers` is no
  longer request data after CODING-1259, so there is nothing to reach. Leave
  the blocklist as is; note it in review.

## Doc updates in this ticket

- Module header src/action_context.rs:1-11: "the entity's registered
  Serializer" language becomes "the serializer this action bound for the
  model" throughout.
- src/action.rs module header (lines 1-13) same adjustment.

## Tests (landed here)

- One action binding two model types: both stages run their own
  `validate`/persistence slot/`on_commit`; assert with recording serializers
  that each slot saw only its own model type (CDN-5 required-test 3).
- Action A and hooked view B bound to *different* serializer instances of the
  same entity in one schema: drive both in one request; assert each write ran
  its own serializer end to end (contributes to required-tests 1 and 9).
- Unbound model inside an action: `save` persists plainly, no slot fires,
  guardrail untouched (required-test 4, action arm).
- Existing `tests/actions.rs` and `tests/agent_runs_example*.rs` pass with
  registrations migrated to pass their bindings at `register_action`.

## Acceptance

- No serializer resolution in action code paths consults anything but the
  action's own `ViewSerializers`.
- `ActionContext::get_serializer` / `get_serializer_for` signatures unchanged
  (the binding travels inside the context; application code does not name
  serializers at call sites — DRF's `get_serializer()` reads the view's
  `serializer_class`, same shape here).
- New tests green; existing action tests green after mechanical migration.
