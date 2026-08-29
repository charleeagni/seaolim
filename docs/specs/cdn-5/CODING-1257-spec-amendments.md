# CODING-1257: Amend the CDN-5 spec before implementation starts

Ticket: CODING-1257. Parent story: CODING-1256.
Amends: `docs/specs/CDN-5-view-scoped-serializers.md` (in place, no renumber —
the CDN-4 precedent from CODING-1246).

## Why

The CDN-5 spec deliberately left four questions open. Review against the
current source resolved all four. Landing the answers in the spec first keeps
every downstream ticket (CODING-1258 through CODING-1263) working from one
document instead of this ticket chain.

## Amendment 1: commit to closure capture, delete the `CurrentView` option

Replace the "Runtime model" paragraph that offers `CurrentView` as an
alternative. The committed design:

- View identity is static at registration time. Every registrar already
  builds its resolver closure at registration (`Field::new(name, ..., move
  |ctx| ...)` in every builder), so the closure captures its own
  `ViewId` and its own `Arc<ViewSerializers>` binding table directly.
- There is no ambient view identity: no task-local, no request datum, no
  `CurrentView` type. Concurrent-request and concurrent-field isolation is
  true by construction because nothing is shared or ambient.
- `CurrentAction` (src/action.rs:28-56) stays exactly as it is. It exists so
  serializer *slots* — which receive no resolver context — can branch on the
  driving action. That is an application-facing concern, orthogonal to
  serializer *selection*, which is library plumbing. Do not generalize
  `CurrentAction` into `CurrentView`.

Required-test 5 ("concurrent views cannot observe each other's active view
identity") must be restated: with closure capture there is no observable
"active view identity" at all; the test instead proves two concurrent
requests hitting two views on the same model each run their own bound
serializer (this merges naturally with required-test 1's leakage proof — see
CODING-1263).

## Amendment 2: name the SignalBuffer rekeying explicitly

The "Serializer execution" section says a row captured under one view must
never be delivered to another view's serializer, but not how. Add:

- `SignalBuffer` rows (src/signals.rs:58-66) are keyed today by entity name
  only. Two views writing the same entity in one request cross-drain.
- The buffer row gains the originating `ViewId`; `capture`, `refresh`,
  `discard`, and `drain` all take and match on `(view, entity)`.
- Full design in `docs/specs/cdn-5/CODING-1261-signal-buffer-rekey.md`.

## Amendment 3: the generated-mutations path

Add `src/generated_mutations.rs` to "Likely implementation areas" and state
the honest constraint: `register_generated_mutations` pushes *upstream*
resolvers (`EntityCreateOneMutationBuilder` et al., src/generated_mutations.rs:99-118),
which never consult seaolim serializers — under CDN-4 generated mutations
already bypass the serializer entirely. The spec's claim that generated
mutations "are views" therefore needs one of the resolutions investigated by
CODING-1258 (swap to SDL-identical hooked builders when bindings are present,
or declare generated views unbindable). Record the spike's outcome here once
it lands.

## Amendment 4: record the migration decision — breaking

Replace the "Compatibility options" section with the decision:

- Breaking. Every write view that wants serializers binds them at its own
  registration. The global `Serializers` schema datum, `Serializers::register`,
  and the `ctx.data_opt::<Serializers>()` lookup (src/serializer.rs:296-341)
  are removed, not deprecated.
- A `(view, model)` pair with no binding keeps the plain write path — the
  same behavior CDN-4 gives an entity with no registered serializer. This is
  the "chosen explicit behavior" for required-test 4: missing binding means
  plain persistence, never a silent fallback to some other view's serializer.
- Rationale to record: the crate is pre-adoption (CDN-4 landed in this same
  effort), and a transitional fallback creates two selection rules that both
  need documentation, tests, and eventual removal.

## Acceptance

- `docs/specs/CDN-5-view-scoped-serializers.md` contains all four amendments,
  written as decisions, with the option language deleted.
- The "Required tests" list is renumbered/reworded per amendment 1 and 4.
- `CONTEXT.md` and CDN-4 docs remain untouched (they describe shipped
  behavior until CODING-1263).
