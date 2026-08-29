# Seaolim

A small library on top of [Seaography](https://github.com/SeaQL/seaography) built for agents.

Most code in the projects that use it is written by coding agents, and base Seaography has traps that agents fall into without noticing. Each trap produces either a silent bug or a few hundred lines of hand-written CRUD that never needed to exist. seaolim turns those gaps into small registration calls, so the agent has less plumbing to reinvent and fewer chances to get it subtly wrong.

It depends on the stock crates.io release (`2.0.0-rc.9`, pinned), calls only public APIs, and adds no schema shapes of its own. A test asserts the generated SDL is byte-identical with and without it.

## One serializer per entity

CDN-4 gives each entity one `Serializer` implementation that owns its write
contract. Row validation, persistence overrides, cross-row rules, and
post-commit observation now live together instead of being registered through
separate hook composers.

| Slot | When it runs | What belongs there |
| --- | --- | --- |
| `validate()` | Once per proposed row, before persistence | Reject or normalize one create, update, or delete |
| `create()` / `update()` | Once per saved row, inside the transaction | Run code around seaolim's callable default persistence |
| `validate_list()` | Once per mutation, before any row is persisted | Inspect or amend the complete write set and query through the open transaction |
| `on_commit()` | Once per affected row, after commit | Observe the persisted row without being able to veto the write |

Implement only the slots the entity needs. The defaults accept the row and use
seaolim's normal persistence path.

```rust
struct NotesSerializer;

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<notes::ActiveModel> for NotesSerializer {
    fn validate(
        &self,
        row: &mut notes::ActiveModel,
        old_row: Option<&notes::Model>,
    ) -> Result<(), String> {
        // Reject or normalize this proposed row. `old_row` is present for
        // update and delete.
        Ok(())
    }

    async fn create(
        &self,
        mut row: notes::ActiveModel,
        default_create: DefaultCreate<'_, notes::ActiveModel>,
    ) -> async_graphql::Result<notes::Model> {
        // Work before the call is pre-save. The returned model includes
        // database-assigned values and is still inside the transaction.
        row.stamp = Set(Some("created-by-serializer".to_owned()));
        let saved = default_create.call(row).await?;
        Ok(saved)
    }

    async fn validate_list(
        &self,
        transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, notes::ActiveModel>],
    ) -> Result<(), String> {
        // Read siblings through `transaction`, then inspect or amend every
        // row. Returning Err rejects the whole write set.
        Ok(())
    }

    async fn on_commit(&self, action: OperationType, row: &notes::Model) {
        // External notifications belong here, after the commit succeeded.
    }
}
```

Register the serializer once as schema data. Registering it does not change
the GraphQL schema.

```rust
let serializers = Serializers::default()
    .register::<notes::ActiveModel, _>(NotesSerializer);

let schema = builder
    .schema_builder()
    .data(database)
    .data(serializers)
    .finish()?;
```

The write order is fixed:

```text
guards and filters
→ per row: validate()
→ once: validate_list()
→ per row: create()/update() around the callable default
           (delete persistence stays with the builder)
→ commit
→ per row: on_commit()
```

An overridden `create()` or `update()` must call its default or explicitly
call `declare_persisted()` or `skip_persistence()`. Returning success without
one of those outcomes fails the mutation and rolls the transaction back. This
makes DRF's easy-to-miss forgotten-`super()` bug loud.

`on_commit()` delivery needs a fresh `SignalBuffer` on every request:

```rust
schema
    .execute(Request::new(query).data(SignalBuffer::default()))
    .await;
```

CDN-4 also closes the old public declaration sites. Existing applications
move rules as follows:

| Before CDN-4 | CDN-4 home |
| --- | --- |
| Save-time normalization or rejection in `before_active_model_save` | `validate()`, or `create()` / `update()` when the code must surround persistence |
| `WriteSetHook` registered through `ComposedWriteSetHooks` | `validate_list()` |
| `Signals` subscription | `on_commit()` |
| Application data-rule composition through `ComposedHooks` | One serializer registered through `Serializers`; standalone entity guards and filters remain one `LifecycleHooks` value |

`ComposedHooks`, `ComposedWriteSetHooks`, `WriteSetHook`, and `Signals` remain
inside seaolim as distribution machinery. They are no longer public APIs.

## The traps, and what changes

### 1. Composing hooks silently disables validation

Seaography's `LifecycleHooksInterface` has five methods. Its own composer, `MultiLifecycleHooks`, forwards four of them. The fifth, `before_active_model_save`, falls through to a default that allows every write untouched. So this refactor, which an agent will happily make, is a security bug:

```rust
// One hook: tenant stamping works.
context.hooks = LifecycleHooks::new(TenantStamp);

// "Just add audit logging." Stamping now silently stops.
// No compile error. No runtime error. Inserts proceed unstamped.
context.hooks = LifecycleHooks::new(
    MultiLifecycleHooks::default().add(TenantStamp).add(AuditLog),
);
```

With seaolim there is nothing to compose: an entity's data rules live on its
serializer (below), and the one internal composer that distributes them
(`ComposedHooks`) forwards all five methods and has no default fallthroughs.
If upstream adds a sixth hook method, adopting it is a visible code change,
not a silent no-op. The unit tests in `src/composed_hooks.rs` reproduce the
upstream bug against the real crate and are written to fail the day upstream
fixes it. `MultiLifecycleHooks` stays banned. Lifecycle hooks an application
still writes itself (entity guards, entity filters) attach as one
`LifecycleHooks::new(...)` value, no composition involved.

### 2. Mutations are all-or-nothing per entity

`register_entity!` publishes create-one, create-batch, update, and delete together or not at all. An agent asked for "create only" has two bad options in the base library: expose writes nobody reviewed, or hand-write a create resolver. A complete hand-written resolver needs guards, input parsing, and error mapping, so it is easy for mistakes to hide there.

With seaolim it is a registration decision:

```rust
seaography::register_entity!(builder, notes, mutation: false);
register_generated_mutations::<notes::Entity, notes::ActiveModel>(
    &mut builder,
    GeneratedMutations::CREATE_ONE,
);
```

Everything else about the entity, resolvers, guards, filters, codecs, stays generated.

### 3. Update and delete run no hooks at all

Base Seaography's generated update is one `update_many`. Delete is one `delete_many`. No per-row hook runs, and SeaORM's own `before_save`, `after_save`, `before_delete`, and `after_delete` behaviors are skipped. Any invariant like "status can only move forward" or "rows in use cannot be deleted" forces a hand-written mutation per entity.

seaolim ships SDL-identical replacements:

```rust
register_hooked_update::<notes::Entity, notes::ActiveModel>(&mut builder);
register_hooked_delete::<notes::Entity, notes::ActiveModel>(&mut builder);
```

The hooked update fetches the matching rows in a transaction and folds the
patch into each row's `ActiveModel`. Each proposed row passes through the
internal save hook and the entity serializer's `validate()`, then the complete
set passes through `validate_list()`. Persistence runs through the
serializer's `update()` slot and its callable default. Delete follows the
same validation path, then the builder deletes each row. Any rejection rolls
the transaction back. SeaORM's row behaviors run because each row still goes
through `ActiveModel::update` or `delete`.

The cost is real: N statements for N matched rows instead of one. At the scale these projects run, that trade is fine. It is recorded in ADR 0001 with a revisit condition.

### 4. Row scoping ignores creates

`entity_filter` scopes reads, updates, and deletes. On create, base Seaography never consults it (upstream issue #233). An agent who wrote a filter saying "callers only see their own workspace" will reasonably believe creates are scoped too. They are not. The insert lands wherever the input says.

seaolim's hooked create-one inserts inside a transaction, then re-selects the new row through the `entity_filter(Create)` condition. Row invisible to the caller means rollback and an error. Same shape as row-level security's `WITH CHECK`.

Restricted model mutations apply the same check whenever their prepared write
is an insert, including natural-key upserts. Their field declaration can also
project the affected-row result to `Boolean!`, which keeps existing flat delete
contracts while seaolim still owns persistence and hook timing.

### 5. Post-save events arrive without the row

`entity_watch` fires after a mutation with an entity name and an action. No row. Callers otherwise have to re-read the table after every write to recover the affected row.

seaolim's serializer has an `on_commit()` slot: after the mutation's
transaction commits, it runs once per affected row with the row as persisted
(for delete, the row that died). It never fires for an aborted mutation.

```rust
#[async_trait]
impl Serializer<notes::ActiveModel> for NotesSerializer {
    async fn on_commit(&self, action: OperationType, row: &notes::Model) {
        // Create, update, and delete all deliver the committed row here
        // when the hooked builders or restricted mutations serve them.
    }
}
```

The row travels through a per-request `SignalBuffer`, so concurrent requests
never see each other's writes. Attach one with
`Request::new(query).data(SignalBuffer::default())`; without it `on_commit`
has nowhere to carry rows and does not fire. Rows are captured after
persistence, so payloads include every amendment.

### 6. A row hook cannot enforce a rule over siblings

`before_active_model_save` sees one folded ActiveModel. It cannot compare
all rows matched by an update, inspect each old revision beside its proposed
replacement, or reject a reorder as one unit. Applications otherwise replace
the whole generated mutation to enforce those rules.

seaolim's builders call the serializer's list-level `validate` slot
(`validate_list` — DRF's `ListSerializer.validate`, renamed because Rust
forbids two methods named `validate` on one trait) once after every row has
passed the per-row slots and before any persistence. The slot receives the
open transaction and the complete write set: update and delete entries pair
the fetched model with the mutable ActiveModel; create entries carry the
mutable ActiveModel.

```rust
#[async_trait]
impl Serializer<notes::ActiveModel> for NotesSerializer {
    async fn validate_list(
        &self,
        transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, notes::ActiveModel>],
    ) -> Result<(), String> {
        // Query current siblings through `transaction`, then inspect or
        // amend every proposed row in `write_set`. Err rejects the set.
        Ok(())
    }
}

let schema = builder
    .schema_builder()
    .data(database)
    .data(Serializers::default().register::<notes::ActiveModel, _>(NotesSerializer))
    .finish()?;
```

The existing `register_hooked_create_one`, `register_hooked_update`, and
`register_hooked_delete` signatures do not change. A rejection returns a
GraphQL error and rolls back the transaction with no row persisted. Within
one serializer, rule order is source order and the first rejection wins.

### 7. A flattened field that writes a set has nowhere to go

`register_restricted_model_mutation` keeps an existing flat field while the
library owns its resolver, but it writes one row. A transactional reorder or
a delete that reassigns its referents writes several rows at once, so the
only remaining option is a hand-written resolver — and a hand-written
resolver runs no hooks.

`register_restricted_model_set_mutation` is its set-shaped sibling. The
domain rule selects and locks the rows; the library runs the per-row save
hooks, the entity serializer's list-level `validate` over the complete set,
persistence, the entity watch, `on_commit` delivery, and returns the rows as
a non-null list.

```rust
#[sea_orm::prelude::async_trait::async_trait]
impl RestrictedModelSetMutation<notes::Entity, notes::ActiveModel> for ReorderNotes {
    async fn prepare(
        &self,
        ctx: &ResolverContext<'_>,
        transaction: &DatabaseTransaction,
    ) -> Result<PreparedModelSet<notes::ActiveModel, notes::Model>> {
        // Lock, read the rows this field writes, return them in write order.
        // The cross-row rule stays in the serializer's validate_list.
    }
}

register_restricted_model_set_mutation::<notes::Entity, notes::ActiveModel, _>(
    &mut builder,
    RestrictedMutationField::new("reorder_notes", OperationType::Update)
        .argument(string_argument("parent_id"))
        .argument(InputValue::new("ordered_ids", TypeRef::named_nn_list_nn(TypeRef::STRING))),
    ReorderNotes,
);
```

Call `.returns_boolean()` on the field declaration when an existing set write,
such as a delete with reassignment, returns a success flag instead of rows.
The registrar still runs every hook and persists the full set in one
transaction, then returns whether the set affected at least one row.

`prepare` answers "which rows, in what order". Everything that reads or
amends siblings belongs in the serializer's list-level `validate`, so an
application still finds one rule per entity in one place.
`tests/restricted_model_set_mutations.rs` is the worked example.

## Why this makes agent code smaller and safer

An agent extending a project on base Seaography has to know six undocumented facts to avoid shipping a bug, and the failure mode for most of them is silence. An agent extending a project on seaolim follows four rules that fit in a CLAUDE.md:

1. Declare every data rule on the entity's one `Serializer` — per-row `validate()`, persistence overrides `create()`/`update()` around the callable default, cross-row `validate_list()`, post-commit `on_commit()`. The old registration points (`ComposedHooks`, `ComposedWriteSetHooks`, `WriteSetHook`, `Signals`) are not public API. Never use `MultiLifecycleHooks`.
2. Register entities with `mutation: false`, then publish writes through the registrars. Pick generated or hooked per operation.
3. Register the serializer once in one `Serializers` schema-data value. A data rule found anywhere else is a defect; a custom mutation needs a recorded reason.
4. Attach a fresh `SignalBuffer` to each request that needs `on_commit()` delivery.

Every rule violation is either impossible (the SDL parity test fails) or reviewable in one line of diff. Custom CRUD collapses to registrar calls plus serializer methods that say only what the rule is.

## What stays upstream

Reads, filters, ordering, pagination, relations, DataLoaders, guards, column codecs, custom fields. seaolim replaces nothing on the read path and adds no types. If you delete every seaolim call, the schema shrinks but nothing generated changes shape.

## Not solved

Field-pathed validation errors. A rejected write returns one entity-level GraphQL error, not per-field paths like DRF serializers. We decided the ergonomics are acceptable for now; see ADR 0001.

## Versions

Pinned to `seaography =2.0.0-rc.9` and `sea-orm =2.0.1` on Rust 1.95.0. The hooked builders copy upstream resolver behavior, so a version bump requires re-running the SDL parity test and re-reading the diff of upstream's `src/mutation/`. The parity assessment in `docs/seaography-drf-parity.md` records what stock behavior was at pin time. Upstream fix drafts live in `docs/upstream/`; each one merged upstream lets a seaolim module be deleted.

## Docs

- `CONTEXT.md` defines the terms used everywhere (hook set, hooked builder, seam, signal, write surface).
- `docs/seaography-drf-parity.md` is the gap analysis against DRF that motivated all of this.
- `docs/adr/0001-hook-composition-strategy.md` records the no-fork decision and its amendments.
- `docs/specs/CDN-4-serializers.md` records the serializer model, slot timing, migration, and guardrails.
- `docs/adr/0003-drf-verbatim-naming.md` records why serializer slots keep DRF's names.
- `tests/` doubles as usage examples. `serializers.rs` shows the per-row slots and the callable default, `list_validate.rs` shows cross-row rules, `on_commit.rs` shows post-commit observation, `hooked_mutations.rs` shows every registrar in one schema. The upstream hook-composition bug reproduction lives in `src/composed_hooks.rs`.
