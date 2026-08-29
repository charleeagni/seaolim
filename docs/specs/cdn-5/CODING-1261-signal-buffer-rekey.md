# CODING-1261: Rekey the SignalBuffer by (view, entity)

Ticket: CODING-1261. Parent story: CODING-1256.
Blocked by: CODING-1259. Blocks: CODING-1263.

## The bug this prevents

`SignalBuffer` rows (src/signals.rs:58-66) carry only an entity name. Every
buffer operation — `capture` (line 69), `refresh` (line 80), `discard` (line
90), `drain` (line 111) — matches on `row.entity == entity`. Once two views
can write the same entity with *different* serializers, entity-only keying
breaks in one request:

1. Mutation field `viewA` (bound serializer SA) writes entity E, captures a
   committed row, and its `deliver_on_commit` has not yet run — or aborted
   after capture on a path whose discard raced.
2. Mutation field `viewB` (bound serializer SB) writes E in the same request
   and drains by entity: it collects `viewA`'s row and hands it to SB's
   `on_commit`.

That is exactly the leakage CDN-5 required-test 1 forbids. Under CDN-4 the
scenario was harmless (one entity, one serializer, `tests/on_commit.rs` /
CODING-1243's two-writes-per-request test covers same-serializer hygiene);
under CDN-5 it delivers rows to the wrong contract.

## Design

### BufferedRow gains the originating view

```rust
struct BufferedRow {
    view: ViewId,          // new
    entity: String,
    row: CapturedRow,
    capture: CaptureFn,
}
```

### Every operation takes and matches the pair

- `capture(&self, view: &ViewId, entity: &str, row, capture_fn)`
- `refresh(&self, view: &ViewId, entity: &str, write_set: &[WriteSetRow])`
- `discard(&self, view: &ViewId, entity: &str)`
- `drain(&self, view: &ViewId, entity: &str) -> Vec<CapturedRow>`

Match predicate everywhere: `row.view == *view && row.entity == entity`.
Retain the entity component even though field names are unique — one view can
write several entities (actions), and the drain at delivery time is per
entity (deliver_on_commit is generic over one `A`).

### Crate-internal wrappers follow

`refresh_write_set_rows`, `discard_write_set_rows` (src/signals.rs:121-135),
`discard_captured_rows_on_error` (lines 141-151), and the serializer-side
`capture_committed_model` / `drain_committed_models` (lines 101-109) all gain
the `view` parameter, supplied by the registrar closures (CODING-1260) and
`BoundSerializer::save` (CODING-1262).

### The legacy `Signals` hook set

`Signals` (src/signals.rs:160-263) is internal, dead-code-allowed machinery
with no live driver since CDN-4. Its `before_active_model_save` /
`entity_watch` impls capture and drain without a view. Two acceptable
treatments, in preference order:

1. Delete `Signals`, `Subscription`, `HandlerFn`, and the `on`/
   `on_with_context` builders outright. CDN-4 already made `on_commit` the
   only public observation surface; CDN-5's rekey makes the view-less hook
   set unimplementable without inventing a fake view. Deleting is less code
   than adapting dead code.
2. If deletion is deferred: give the hook-set path a reserved
   `ViewId("::signals")` sentinel so it cannot collide with any real field
   name (GraphQL names cannot contain `:`). Do not let the sentinel leak into
   public docs.

Choose 1 unless something in the CDN-2 write-set-hooks spec still names
`Signals` as a distribution target — check
`docs/specs/CDN-2-complete-write-set-hooks.md` before deleting.

### Refresh ordering fragility — make it explicit

`refresh` (lines 80-88) zips buffered rows against the amended write set *by
order*. That was already delicate; with view keying the filter narrows to one
view's rows, which makes the zip strictly safer (a concurrent view's rows can
no longer interleave into the zip). Add a comment stating the invariant the
zip relies on: within one (view, entity), capture order equals write-set
order because both come from the same builder loop.

## Module doc update

Rewrite the header paragraph (src/signals.rs:16-28): capture/discard/drain
are per (view, entity); a failed mutation discards only its own view's rows;
the fresh-`SignalBuffer`-per-request requirement stands unchanged (the buffer
is still request-scoped data, the rekey guards *within* a request).

## Tests (landed here, not deferred to CODING-1263)

- Two views, same entity, same request: view A writes and aborts after
  capture; view B writes and commits; B's serializer `on_commit` receives
  exactly B's rows. (The CDN-5 leakage core.)
- Two views, same entity, both commit in one request: each serializer's
  `on_commit` sees only its own rows, in its own persistence order.
- The existing CODING-1243 two-writes test keeps passing unmodified in
  behavior (its registration calls migrate mechanically).

## Acceptance

- No buffer operation matches on entity alone; grep for `row.entity ==`
  proves the pair predicate.
- `Signals` deleted (or sentinel-keyed with the documented reservation).
- New leakage tests green; `tests/on_commit.rs` green.
