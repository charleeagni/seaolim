# CODING-1258: Spike — can generated mutations carry a view binding?

Ticket: CODING-1258. Parent story: CODING-1256.
Blocks: CODING-1259 (the registry's shape depends on this answer).

## The problem

CDN-5 declares generated mutations to be views (required-test 9 runs the
lookup rule on the generated path). But `register_generated_mutations`
(src/generated_mutations.rs:75-119) pushes *upstream* Seaography resolvers:

```rust
builder.mutations.push(EntityCreateOneMutationBuilder { context }.to_field::<T, A>());
```

Upstream resolvers know nothing about seaolim serializers. Under CDN-4,
generated mutations already bypass the serializer completely — no
`validate`, no `create`/`update` slot, no `validate_list`, no `on_commit`
capture. The signals module documents the related asymmetry: upstream's
bundle fires the save hook only on create (src/signals.rs:10-14).

So "bind a serializer to a generated view" cannot be implemented by threading
a lookup into code we don't own.

## Candidate resolutions to evaluate

### A. Swap-in: bound generated views become hooked builders underneath

`register_generated_mutations` gains the same binding parameter as every
other registrar. When a binding table is non-empty:

- `create_one` registers `HookedCreateOneMutationBuilder` instead of the
  upstream builder — already SDL-identical, pinned by
  `tests/hooked_mutations.rs` (src/hooked_create_one_mutation.rs:1-16).
- `update` registers `HookedUpdateMutationBuilder` (same pinning).
- `delete` registers `HookedDeleteMutationBuilder` (same pinning).
- `create_batch` has **no hooked equivalent today**. Evaluate the cost of a
  `HookedCreateBatchMutationBuilder` (upstream
  `EntityCreateBatchMutationBuilder` is the template; the hooked create-one
  builder shows every seam: per-row save hook, per-row validate, one
  write-set pass over the whole batch — which is exactly `validate_list`'s
  DRF ListSerializer moment — per-row persistence slot, create-filter
  enforcement, capture, commit). If the cost is a day, build it inside
  CODING-1260; if more, `create_batch` with a binding is a registration-time
  panic with a clear message, and the limit is documented.

When the binding table is empty, keep pushing upstream builders unchanged —
zero behavior change for binding-free schemas.

### B. Unbindable: generated views reject bindings

`register_generated_mutations` keeps its signature; passing bindings is not
possible; docs state that a view needing a serializer must register through
a hooked builder (SDL-identical anyway). Required-test 9 narrows to "hooked,
restricted one-row, restricted set, and action paths follow one lookup rule;
generated paths have no serializer, by documented design".

## What the spike must produce

1. A diff-level answer for A: confirm each hooked builder's SDL parity holds
   when substituted *by `register_generated_mutations`* (the parity tests
   currently exercise the `register_hooked_*` entry points; the swap must
   reuse the same `Field` construction so parity is inherited, not re-proven).
2. A cost estimate for `HookedCreateBatchMutationBuilder`: enumerate what the
   upstream batch resolver does (input parsing, per-row prepare, insert_many
   vs per-row insert, result shape) and whether per-row insert changes
   observable behavior (returned order, rows-affected semantics, error text).
3. A recommendation recorded as amendment 3 in
   `docs/specs/CDN-5-view-scoped-serializers.md` (CODING-1257 leaves the slot
   open for this).

## Default position

Prefer A with the batch caveat. The hooked builders exist precisely to be
SDL-identical upgrades of the generated bundle; making bindings trigger the
upgrade keeps "generated" a registration convenience rather than a separate
semantic class. B is the fallback if batch parity turns out expensive and
we'd rather not ship a panic arm.

## Acceptance

- A short findings note appended to this file (Spike outcome section).
- The CDN-5 spec's generated-path section updated with the decision.
- No production code changes land from this ticket beyond throwaway spike
  branches; implementation happens in CODING-1260.

## Spike outcome

Choose resolution A. Generated mutations can carry view bindings without a
second serializer-selection rule. CODING-1260 should keep the current upstream
fields when a generated view has no bindings. When bindings are present, it
should push the existing hooked create-one, update, and delete fields, and a
new hooked create-batch field.

### SDL substitution

The existing hooked builders already construct the same public `Field` as the
upstream builders. Each takes its field name from the matching upstream
builder's `type_name`, uses the same input and output type names, and declares
the same arguments. `hooked_bundle_is_sdl_identical_to_native_bundle` compares
the complete schemas byte for byte. That mixed bundle uses hooked create-one,
update, and delete fields alongside upstream create-batch.

`register_generated_mutations` should call those same hooked `to_field`
methods when it sees bindings. It must not copy their field construction.
Parity is then inherited from the existing builders. The CDN-5 regression test
should exercise the generated registrar with bindings and compare its SDL to
the binding-free generated bundle.

### Create-batch cost and behavior

Seaography 2.0.0-rc.9's `EntityCreateBatchMutationBuilder` does the following:

1. Opens one transaction and reads the `data` argument as a list.
2. For each input, parses an object, checks every field guard, prepares an
   `ActiveModel`, runs `before_active_model_save`, and calls
   `ActiveModel::insert` on the open transaction.
3. Appends each returned model to a vector, commits once, runs
   `entity_watch` once, and returns a non-null list of non-null models.

There is no `insert_many` path and no rows-affected result to preserve. The
upstream resolver already inserts one row at a time, and the result vector
keeps input order.

A hooked batch builder is a direct extension of the hooked create-one
resolver. It prepares the rows and runs per-row save hooks and serializer
`validate` calls, then passes all rows through one `run_write_set_rules` call
before persistence. It calls the serializer's `create` slot once per row on
the same transaction, applies the create filter to each persisted row,
captures rows in persistence order, commits once, runs the watch, and delivers
`on_commit` rows. Any failure discards captures and rolls back the whole
batch.

The public result shape and ordering stay unchanged. Bound batches may report
serializer, write-set, or create-filter errors that the upstream path cannot
produce. Preparing and validating the complete set before insertion can also
change which error wins when a later input is invalid and an earlier insert
would have failed at the database. That difference follows the documented
`validate_list` lifecycle. Binding-free batches retain the upstream resolver
and its exact behavior.

Implementation plus focused lifecycle and SDL tests is about one working day.
Build `HookedCreateBatchMutationBuilder` in CODING-1260. If that builder cannot
ship with the registrar change, reject a bound `create_batch` at registration
with a fixed, tested message. Never accept the binding and silently run the
upstream resolver.
