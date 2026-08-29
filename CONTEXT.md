# seaolim ubiquitous language

Terms used in code, docs, tests, and conversation. If a word here drifts
from the code, fix one of them.

- **Generated contract** — a query or mutation Seaography derives from a
  SeaORM entity. The default way anything reaches the API.
- **Mutation bundle** — the four generated writes for one entity:
  create-one, create-batch, update, delete. Upstream publishes it
  all-or-nothing.
- **Selective registration** — publishing only chosen writes from the
  bundle via `register_generated_mutations`, with the entity registered
  `mutation: false`.
- **View.** One registered GraphQL mutation field. Generated, hooked,
  restricted, set, and action mutations are all views.
- **Serializer binding.** The serializer selected for one `(view, model)`
  pair. Another view over the same model may bind a different serializer.
- **ViewSerializers.** The binding table passed to one registrar. It maps
  each bound `ActiveModel` type to that view's serializer and is never request
  data.
- **Hook set** — one implementation of `LifecycleHooksInterface` carrying
  one rule (a guard, a filter, a stamp, a watch).
- **Composite hook** — `ComposedHooks`, the composer of hook sets. Since
  CDN-4 it is internal machinery, not public API; upstream
  `MultiLifecycleHooks` stays banned (it drops the save hook — pinned by
  the unit tests in `src/composed_hooks.rs`).
- **Save hook** — `before_active_model_save`: inspect, mutate, or block a
  row before Seaography persists it. Upstream sends it only on create; the
  hooked builders below extend it to update and delete.
- **Write set** — every row one mutation will create, update, or delete.
  Update and delete members pair the fetched old row with the mutable
  ActiveModel used for persistence.
- **Write-set hook** — internal machinery (`WriteSetHook` /
  `ComposedWriteSetHooks`, not public since CDN-4) carrying a cross-row
  rule once over the complete write set, inside the open transaction,
  after per-row slots and before persistence. Applications author
  cross-row rules as the serializer's list-level validate
  (`validate_list`), which the builders distribute through this pass.
  Upstream has no set-level equivalent.
- **Restricted mutation** — an existing flattened field whose resolver,
  transaction, hooks, and persistence the library owns. One row through
  `register_restricted_model_mutation`; a complete set through
  `register_restricted_model_set_mutation`, whose `prepare` selects and
  orders the rows and whose cross-row rule lives in the entity
  serializer's list-level validate.
- **Hooked builder** — seaolim's SDL-identical replacement for a generated
  create-one, update, or delete mutation. It adds the per-row and set-level
  hook calls that upstream lacks, plus create scoping. Drift against
  upstream is pinned by an SDL-parity test.
- **Serializer** — an object bound to one or more views for a model. It owns
  `validate()` per row plus `create()` and `update()` around a callable
  default. A model may use different serializers in different views, and a
  serializer type may be reused by several views. Bindings never change the
  SDL.
- **List-level validate** — the serializer's `validate_list` slot (DRF's
  list-wrapper `validate`; Rust forbids a second `validate` on one trait).
  Runs once per mutation over the complete write set, after per-row
  `validate()` and before persistence, with the open transaction for
  reads. May amend rows or reject the whole set; a rejection rolls back
  with no row persisted. Replaces write-set hook authoring.
- **on_commit** — the serializer's post-commit observation slot: after the
  mutation's transaction commits, once per affected row, carrying the row
  as persisted (for delete, the row that died). It cannot veto and never
  fires for aborted mutations. Delivery rides the signal-buffer
  capture/drain machinery, so callers attach a fresh `SignalBuffer` per
  request. Named for `transaction.on_commit` semantics — never
  `post_save`, which would promise the wrong transaction scope.
- **Callable default** — the explicit `super()` stand-in
  (`DefaultCreate`/`DefaultUpdate`) handed to a persistence slot: a
  consuming handle that performs seaolim's standard save and records that
  it ran. A slot that returns success without calling it — and without the
  named `declare_persisted()`/`skip_persistence()` escape hatches — trips
  the forgotten-default-call guardrail: the mutation fails and rolls back
  instead of silently persisting nothing.
- **Signal** — a post-commit event carried through a per-request
  `SignalBuffer`. Since CDN-4 the `Signals` hook set is internal
  machinery; applications observe committed rows through the serializer's
  `on_commit()`, which rides the same capture/drain buffer.
- **Action** — a custom command published as one GraphQL mutation
  (CDN-3, DRF-verbatim: a `ViewSet` custom action): an
  application-authored async function that orchestrates argument
  validation, scoped reads, staged writes, and external side effects
  through an opaque action context — never through raw SeaORM. Not a
  replacement for generated CRUD.
- **Stage** — one committed write inside an action: a fresh short-lived
  transaction running the full write lifecycle, committed before the
  action continues. A later failure never rolls back an earlier stage;
  the error instead carries the durable row's ID (ADR 0002). No
  transaction is held across an external call.
- **Patch** — the narrow description of the change an action's update
  stage applies: it names only explicitly writable columns and is folded
  into the scoped, freshly fetched row, so an action cannot smuggle an
  arbitrary write past field guards.
- **Current action** — the identity of the action a request is
  executing, available where rules are declared (DRF-verbatim:
  `self.action`), so a guard or serializer rule can vary by which action
  is driving the write.
- **Seam** — hand-written code where a generated contract cannot express
  the behavior. Every seam carries a recorded reason.
- **Override record** — the written justification a seam must have: the
  missing capability, why generated facilities cannot express it, and the
  test that keeps it narrow.
- **Blast radius** — the surface a change can affect. The design goal is
  one field or one rule per override, never a whole endpoint.
- **Write surface** — everything callers can mutate: published bundle
  members, seams, and action mutations. Every action stage commits
  through the same guarded write path as the published writes, and
  action code has no raw SeaORM access, so an action widens the surface
  only by the mutation it declares (ADR 0002). Column skip policies
  apply even to entities registered `mutation: false`, so registration
  changes cannot silently widen it.
