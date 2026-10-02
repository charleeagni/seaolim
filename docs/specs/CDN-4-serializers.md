# CDN-4: Serializers — one object per entity owning the data contract

> CDN-5 supersedes CDN-4's serializer selection and registration rules. See
> [CDN-5: View-scoped serializers](CDN-5-view-scoped-serializers.md). The slot
> lifecycle and persistence guardrails in this document remain authoritative.

## Status

Implemented as part of the DRF view + serializer restructuring (story
CODING-1241). Custom command actions (CDN-3) use this serializer lifecycle.
CDN-5 supersedes the original model-only selection and registration API.

The model-only registry and API examples below are historical. Use the
[API guide](../api.md#serializers) for current view-scoped registration and
the [migration table](../api.md#cdn-4-to-cdn-5-registration-migration) when
adapting CDN-4 code. The slot lifecycle and persistence guardrails remain
the contract implemented by the library.

## Problem statement

Seaolim closes Seaography's write-path gaps, but an application today
declares one entity's data rules across four unrelated public sites:

1. Hook sets registered in `ComposedHooks` (guards, filters, save-time
   normalization and rejection, signal subscriptions).
2. Cross-row rules registered in `ComposedWriteSetHooks`.
3. Per-column input/output conversions in Seaography's `TypesMapConfig`
   (`BuilderContext` column options).
4. Field policies (per-field read/write permission and column skips)
   registered against the builder context.

A reader who asks "what may be written to this entity, and what happens
when it is?" must reconstruct the answer from four registration points in
different files, each with its own composition order and its own erased
types. There is no single artifact that owns an entity's data contract,
and nothing in the file tree says where a new rule belongs. Django REST
Framework solved exactly this with the serializer: one class per entity,
in one file, that is the only place data rules live.

## Solution

Adopt DRF's serializer structure verbatim. Each entity gets one
serializer object, in its own file, that owns the entity's whole data
contract. The serializer is the only public way to declare data rules;
the four current declaration sites become internal machinery that seaolim
drives from the serializer.

Slot names are DRF's, verbatim, even where they cut against Rust idiom
(the DRF-verbatim naming rule gets its own ADR under story CODING-1241;
deviations forced by Rust are noted in doc comments on the slot).

### Slot taxonomy

Four slots, DRF verbatim. Every slot has a default; an application
overrides only the slots it needs.

**`validate()`** — object-level validation, per row.
Receives the proposed row (and, on update and delete, the fetched old
row) and may reject it or normalize its values. No side effects: it must
not write, and it gets no database handle. Runs once per proposed row,
for create, update, and delete alike.
Transaction scope: inside the mutation's open transaction, after entity
guards, field guards, and entity filters, before any persistence.
A rejection aborts the mutation and rolls back the transaction.

**`create()` / `update()`** — persistence owners with a callable default.
These slots OWN persistence, exactly as in DRF. Each receives the
validated row and a callable default; the default performs seaolim's
standard persistence for that row (SeaORM `ActiveModel` insert or update,
row behaviors included — the hooked builders' current write path).
Code that must run before the save goes before the default call; code
that must run after the save (but before commit) goes after it — the DRF
`super().create(...)` idiom. There are no `pre_save`/`post_save` slots
and none will be added: DRF 3 deleted those hooks in favor of wrapping
the default call, and this spec follows that decision.
Transaction scope: inside the mutation's open transaction. Everything an
override does around the default call is pre-commit; an error aborts the
mutation and rolls back the transaction, including rows already persisted
earlier in the same write set.
Delete has no persistence slot: deletion stays with the builder, and its
row passes through `validate()` and list-level `validate()` like any
other write-set member.

**List-level `validate()`** — cross-row validation over the write set.
DRF `ListSerializer` semantics: the application authors the child
serializer once, and seaolim provides the list wrapper — there is no
second object to write for multi-row mutations. The slot receives the
complete write set (create rows; update and delete rows paired with their
fetched old models) and the open transaction for supporting reads. It may
amend rows or reject the whole set; it must not persist anything itself.
This slot replaces `WriteSetHook` authoring. It keeps that hook's
contract: it runs once per mutation, after every row has passed per-row
`validate()`, before any row is persisted, and a rejection rolls back the
transaction with no row persisted.
Transaction scope: inside the mutation's open transaction; reads through
the provided transaction observe the same snapshot the pending writes
will commit into.

**`on_commit()`** — post-commit observation.
Runs after the mutation's transaction has committed, once per affected
row, carrying the row as persisted (post-amendment). Observation only:
its return is ignored, it cannot veto or roll back the write, and any
error it raises is not surfaced as a mutation failure. Delivery uses the
existing `Signals`/`SignalBuffer` machinery underneath, so callers still
attach a fresh `SignalBuffer` per request.
The name is `on_commit`, never `post_save`: Django's `post_save` signal
fires at save time, inside the transaction, before commit — naming this
slot `post_save` would promise the wrong transaction scope. `on_commit`
matches Django's `transaction.on_commit` semantics, which is what this
slot actually has.

### Slot execution order

For one mutation the order is fixed:

```text
entity guard → field guards → entity filter
→ per row: validate()                          [open transaction]
→ once:    list-level validate()               [open transaction]
→ per row: create()/update() wrapping the      [open transaction]
           callable default (delete: builder
           deletes the row)
→ commit
→ per row: on_commit()                         [after commit]
```

### The forgotten-default-call guardrail

DRF's classic failure is an overridden `create()` that forgets
`super().create()`: the request succeeds and nothing is saved. The Rust
port makes that loud. The callable default is a consuming handle that
records whether it ran. When a `create()` or `update()` override returns
success without having either invoked the default or explicitly declared
that it persisted (or deliberately skipped persisting) the row itself,
seaolim treats the result as an error: the mutation fails, the
transaction rolls back, and the error names the serializer and slot.
Silently writing nothing is never an outcome.

### Field declarations and conversions

Per-column input/output conversions remain Seaography `TypesMapConfig`
column options underneath — this spec does not fork or re-implement
Seaography's codec layer, and that guarantee is stated and tested. What
changes is who writes to it: the serializer's field declarations are the
public surface, and seaolim translates them into `TypesMapConfig`
registrations (and field policies) during schema build. Applications no
longer touch `TypesMapConfig` directly.

### One file per entity

One serializer per entity, in one file, named for the entity. The
serializer file is where a reader finds the entity's data contract:
field declarations, `validate()`, persistence overrides, list-level
rules, and post-commit observers. Views (CDN-3 actions) orchestrate;
serializers own data rules. A data rule found anywhere else is a defect.

## Breaking change

This is a breaking release, stated plainly: **the four current
declaration sites stop being public.** `ComposedHooks`,
`ComposedWriteSetHooks`, `TypesMapConfig` column-conversion registration,
and field-policy registration go internal (`pub(crate)`). They remain the
machinery — the serializer compiles down to them — but applications can
no longer register hook sets, write-set hooks, conversions, or field
policies directly, and code that does so stops compiling.

### Migration

| Old public site | New home |
| --- | --- |
| Hook set: save-time normalize/reject (`before_active_model_save`) | `validate()`, or wrap the default in `create()`/`update()` when the logic must surround the save |
| Hook set: entity/field guards, entity filters | Serializer field and entity policy declarations |
| `WriteSetHook` in `ComposedWriteSetHooks` | List-level `validate()` on the same entity's serializer |
| `Signals` subscription | `on_commit()` |
| `TypesMapConfig` column conversion | Serializer field declaration (compiled to `TypesMapConfig` underneath) |
| Field policy / column-skip registration | Serializer field declaration |

Behavior preserved across the migration: composition order becomes source
order within one serializer (one object per entity removes the
cross-object ordering question); first rejection wins; amendments flow
forward; SDL stays byte-identical, pinned by the existing parity test.

## User stories

1. As an application developer, I want one serializer file per entity, so
   that the entity's whole data contract is readable in one place.
2. As an application developer, I want `validate()` to reject or
   normalize a proposed row without side effects, so that validation is
   safe to run on every write path.
3. As an application developer, I want `create()` and `update()` to own
   persistence around a callable default, so that pre- and post-save
   logic wraps the standard write instead of hooking into it.
4. As an application developer, I want a forgotten default call to fail
   the mutation loudly, so that an override can never silently persist
   nothing.
5. As an application developer, I want list-level `validate()` over the
   complete write set, so that cross-row rules live on the same
   serializer as row rules, authored once.
6. As an application developer, I want `on_commit()` to observe committed
   rows, so that external notifications never fire for rolled-back
   writes.
7. As an application developer, I want per-column conversions declared on
   the serializer but executed by Seaography's `TypesMapConfig`, so that
   the codec layer stays upstream's.
8. As an API caller, I want a rejected write to return one clear GraphQL
   error and a fully rolled-back transaction, so that I never observe a
   partial write set.
9. As an existing seaolim user, I want a migration table from each
   removed public site to its serializer slot, so that upgrading is
   mechanical.
10. As a maintainer, I want the four old declaration sites internal, so
    that no new code path can bypass the serializer contract.

## Implementation decisions

- The serializer is one object (trait implementation) per entity,
  registered once with the schema builder; registration replaces the
  application-facing composer plumbing.
- Slot names are DRF's: `validate`, `create`, `update`, `on_commit`, and
  the list wrapper's `validate`. Rust-forced deviations (e.g. explicit
  handles instead of `super()`) are documented on the slot itself.
- The callable default for `create()`/`update()` is a consuming handle
  whose invocation state the builder checks after the slot returns; the
  not-persisting escape hatch is explicit and named, never implied.
- Per-row `validate()` receives no database handle; list-level
  `validate()` receives the open `DatabaseTransaction` for reads, exactly
  as `WriteSetHook::before_write_set` does today.
- `on_commit()` rides the existing `Signals` capture/drain mechanism;
  signal-buffer hygiene fixes (CODING-1243) land before or with it so
  aborted mutations never leak captured rows into `on_commit()`.
- The hooked builders (create-one, update, delete) and the restricted
  mutations become the callers of serializer slots; their registration
  signatures and the generated SDL do not change.
- Implementation lands across CODING-1248 (serializer object,
  create/update slots, callable defaults, guardrail) and CODING-1249
  (list-level validate, `on_commit`, old sites go internal).

## Testing decisions

- Test at the GraphQL schema boundary, as CDN-2 established: assert
  mutation responses and committed database state.
- Verify each slot's transaction scope: a `validate()` or list-level
  rejection rolls back everything; work wrapped around the default call
  commits or rolls back atomically with the row; `on_commit()` fires only
  after commit and never for aborted mutations.
- Verify the guardrail: an override returning success without invoking
  the default (and without the explicit escape hatch) fails the mutation
  with an error naming the serializer and slot.
- Verify list semantics: the child serializer authored once serves both
  single-row and multi-row mutations; the list slot sees every row,
  including deletes with their old models.
- Verify a serializer field conversion round-trips through
  `TypesMapConfig` (the "underneath" guarantee).
- Compare SDL with and without registered serializers: byte-identical.
- Compile-fail or visibility tests pin the breaking change: the four old
  registration sites are not nameable from outside the crate.

## Out of scope

- Views / custom command actions (CDN-3 rewrite, CODING-1246 and story
  CODING-1252).
- Per-field `validate_<field>()` slots and field-pathed validation
  errors (future work; entity-level errors remain).
- A set-level slot for Seaography's generated create-batch mutation
  (unchanged from CDN-2).
- Replacing Seaography's codec layer or carrying a dependency fork.
- Renaming or re-timing the underlying Seaography lifecycle hooks.
- Application-specific rules in seaolim itself.

## Further notes

The slot taxonomy is deliberately smaller than the mechanism set it
replaces: guards, filters, save hooks, write-set hooks, and signals were
mechanisms; `validate`, `create`/`update`, list `validate`, and
`on_commit` are the four questions an entity's contract must answer —
is this row acceptable, how is it saved, is this set acceptable, and who
hears about it afterwards. Anything that cannot be phrased as one of
those four belongs in a view, not a serializer.

This specification assumes the repository's pinned Seaography and SeaORM
versions. A dependency upgrade must rerun SDL parity before changing
these decisions.
