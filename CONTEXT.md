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
- **Hook set** — one implementation of `LifecycleHooksInterface` carrying
  one rule (a guard, a filter, a stamp, a watch).
- **Composite hook** — `ComposedHooks`, the single application-owned
  composer of hook sets. The only composition mechanism; upstream
  `MultiLifecycleHooks` is banned (it drops the save hook — see
  `tests/hook_forwarding.rs`).
- **Save hook** — `before_active_model_save`: inspect, mutate, or block a
  row before Seaography persists it. Upstream sends it only on create; the
  hooked builders below extend it to update and delete.
- **Write set** — every row one mutation will create, update, or delete.
  Update and delete members pair the fetched old row with the mutable
  ActiveModel used for persistence.
- **Write-set hook** — one implementation of seaolim's `WriteSetHook`
  carrying a cross-row rule. It runs once over the complete write set,
  inside the open transaction, after save hooks and before persistence.
  `ComposedWriteSetHooks` is its application-owned composer; hooks run in
  registration order and the first `Block` wins. Upstream has no set-level
  equivalent.
- **Restricted mutation** — an existing flattened field whose resolver,
  transaction, hooks, and persistence the library owns. One row through
  `register_restricted_model_mutation`; a complete set through
  `register_restricted_model_set_mutation`, whose `prepare` selects and
  orders the rows and whose cross-row rule stays in a write-set hook.
- **Hooked builder** — seaolim's SDL-identical replacement for a generated
  create-one, update, or delete mutation. It adds the per-row and set-level
  hook calls that upstream lacks, plus create scoping. Drift against
  upstream is pinned by an SDL-parity test.
- **Serializer** — the per-entity object (CDN-4, DRF-verbatim) owning the
  entity's data contract: `validate()` per row plus `create()`/`update()`
  that own persistence around a callable default. One serializer per
  entity, in one file, registered once via `Serializers` schema data; the
  hooked builders drive their writes through it. Registration never
  changes the SDL.
- **Callable default** — the explicit `super()` stand-in
  (`DefaultCreate`/`DefaultUpdate`) handed to a persistence slot: a
  consuming handle that performs seaolim's standard save and records that
  it ran. A slot that returns success without calling it — and without the
  named `declare_persisted()`/`skip_persistence()` escape hatches — trips
  the forgotten-default-call guardrail: the mutation fails and rolls back
  instead of silently persisting nothing.
- **Signal** — a post-commit event delivered by the `Signals` hook set via
  a per-request `SignalBuffer`. Carries the affected row wherever the save
  hook ran: create always; update and delete when the hooked builders serve
  them.
- **Seam** — hand-written code where a generated contract cannot express
  the behavior. Every seam carries a recorded reason.
- **Override record** — the written justification a seam must have: the
  missing capability, why generated facilities cannot express it, and the
  test that keeps it narrow.
- **Blast radius** — the surface a change can affect. The design goal is
  one field or one rule per override, never a whole endpoint.
- **Write surface** — everything callers can mutate: published bundle
  members plus seams. Column skip policies apply even to entities
  registered `mutation: false`, so registration changes cannot silently
  widen it.
