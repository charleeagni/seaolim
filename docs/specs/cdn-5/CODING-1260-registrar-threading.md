# CODING-1260: Thread view bindings through every registrar

Ticket: CODING-1260. Parent story: CODING-1256.
Blocked by: CODING-1259. Blocks: CODING-1263.

Every mutation registrar constructs a `ViewId` from its field name, wraps its
`ViewSerializers` argument in an `Arc`, and captures both in the resolver
closure it already builds. All serializer lookups inside the closure resolve
against the captured table; all capture/refresh/discard/deliver calls carry
the `ViewId`.

## New public signatures

```rust
pub fn register_hooked_create_one<T, A>(builder: &mut Builder, serializers: ViewSerializers)
pub fn register_hooked_update<T, A>(builder: &mut Builder, serializers: ViewSerializers)
pub fn register_hooked_delete<T, A>(builder: &mut Builder, serializers: ViewSerializers)

pub fn register_restricted_model_mutation<T, A, H>(
    builder: &mut Builder,
    declaration: RestrictedMutationField,
    hook: H,
    serializers: ViewSerializers,
)
pub fn register_restricted_model_set_mutation<T, A, H>(
    builder: &mut Builder,
    declaration: RestrictedMutationField,
    hook: H,
    serializers: ViewSerializers,
)

pub fn register_action<T, H>(
    builder: &mut Builder,
    field: ActionField,
    action: H,
    serializers: ViewSerializers,
)

pub fn register_generated_mutations<T, A>(
    builder: &mut Builder,
    mutations: GeneratedMutations,
    serializers: ViewSerializers,   // shape depends on CODING-1258's outcome
)
```

Breaking change, no deprecation shims (amended spec, amendment 4).

## Per-file work

### src/hooked_create_one_mutation.rs

- `to_field` gains `view: ViewId`, `serializers: Arc<ViewSerializers>`;
  `register_hooked_create_one` builds `ViewId` from
  `EntityCreateOneMutationBuilder { context }.type_name::<T>()` (the same
  string already passed to `Field::new` at line 56).
- Line 110 `serializer_for::<A>(&ctx)` → `serializers.get::<A>()`.
- Line 123 `run_write_set_rules::<T, A>(...)` gains `&serializers, &view`.
- Line 184 `capture_on_commit_row::<A>(&ctx, &object_name, ...)` gains
  `&serializers, &view`; line 194 `deliver_on_commit::<A>` likewise.
- Line 97 `discard_captured_rows_on_error(&ctx, &object_name, ...)` gains
  `&view` (discard must match the new buffer key — CODING-1261).

### src/hooked_update_mutation.rs

Same pattern: view from `EntityUpdateMutationBuilder::type_name::<T>()`
(line 65); lookup at line 122; write-set rules at line 161; capture at line
200; deliver at line 213; discard span at line 118.

### src/hooked_delete_mutation.rs

Same: view from `EntityDeleteMutationBuilder::type_name::<T>()` (line 60);
lookup at line 92; write-set rules at line 126; capture at line 145; deliver
at line 156; discard span at line 91.

### src/restricted_model_mutation.rs

- View from `declaration.name` (line 147's `Field::new` argument).
- Capture at line 197 and deliver at line 206 gain `&serializers, &view`;
  discard span at line 166 gains `&view`.
- Note: this builder has no per-row `validate` / persistence-slot calls today
  (the hook prepares, the builder persists plainly at lines 171/184/191).
  CDN-5 does not change that division — restricted one-row mutations run the
  serializer's `on_commit` only, exactly as CDN-4 left them. If the bound
  table contains a serializer for `A`, `validate`/`validate_list`/persistence
  slots still do not run on this path; only capture/deliver use the binding.
  Document this in the module header (it is today's behavior, now stated).

### src/restricted_model_set_mutation.rs

- View from `declaration.name` (line 146).
- `run_write_set_rules` at line 173 (this path *does* run `validate_list`),
  capture at line 212, deliver at line 226, discard span at line 164 — all
  gain the new parameters.

### src/action.rs

- `register_action` gains `serializers: ViewSerializers`; wraps in
  `Arc` and passes it plus `ViewId::from(field.name)` into
  `ActionContext::new` (line 168). Details in CODING-1262.
- `CurrentAction` unchanged.

### src/generated_mutations.rs

Per CODING-1258's decision. Under resolution A: when
`serializers.is_empty()`, push upstream builders exactly as today (lines
99-118); when non-empty, push the hooked builders' `Field`s with the same
view/table capture as the `register_hooked_*` paths, and handle
`create_batch` per the spike outcome (new hooked batch builder, or a
registration-time panic with message text fixed in the test).

### src/write_set_hooks.rs

- `run_write_set_rules` signature per CODING-1259; the internal
  `ComposedWriteSetHooks` path (lines 188-191) is unchanged (entity-keyed,
  internal, dead-code-allowed).

## Ordering invariant to preserve

In every builder the sequence stays: entity guard → field guards → begin
transaction → (prepare/fold rows) → per-row save hook → per-row
`validate` → `validate_list` via write-set pass → persistence slot with
callable default → create-filter enforcement → capture → commit →
`entity_watch` → `deliver_on_commit`. This ticket relocates *lookups*, never
stages. `tests/on_commit.rs`, `tests/list_validate.rs`, and
`tests/serializers.rs` are the regression net; they must pass with only
registration-call migration.

## Acceptance

- All seven registrars compile with the new signatures; `serializer_for` has
  no remaining callers and is deleted.
- Full suite green after mechanical test migration.
- SDL parity tests byte-identical.
- Module headers updated where behavior is now stated (restricted one-row
  note above).
