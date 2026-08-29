# CODING-1263: Required tests, example migration, and documentation

Ticket: CODING-1263. Parent story: CODING-1256.
Blocked by: CODING-1260, CODING-1261, CODING-1262.

The closing ticket: prove the nine CDN-5 required tests, migrate everything
that still speaks CDN-4, and update the docs that were frozen until the
implementation settled.

## The nine required tests

New integration suite `tests/view_scoped_serializers.rs` (plus additions
noted below in existing suites). Use the established test pattern: in-memory
schema, recording serializers that log `(slot, view-discriminating marker,
row)` into a shared `Mutex<Vec<_>>`, fresh `SignalBuffer` per request.

1. **Two views, same model, different serializers, no leakage.** Register
   `updateWorkItemA` and `updateWorkItemB` (restricted) over one entity with
   serializers SA and SB. Drive both in one request and in two concurrent
   requests. Assert every slot invocation (`validate`, `validate_list`,
   `update`, `on_commit`) logged under the view that owns it. This absorbs
   old required-test 5 (concurrent isolation) per the amended spec: with
   closure capture there is no ambient identity to observe, so isolation is
   proven by slot attribution under concurrency (`tokio::join!` on two
   `schema.execute` futures sharing one connection pool).
2. **One serializer type, two views.** Bind one `S` (unit struct) in two
   views; both run it; assert both paths executed the same rules.
3. **One action, two model types.** Covered by CODING-1262's test; keep it
   there, reference it from the suite's doc comment rather than duplicating.
4. **Missing binding behavior.** For each path (hooked, restricted one-row,
   restricted set, action): a view with `ViewSerializers::default()` persists
   plainly — no slot fires, writes succeed. Assert the recording log is
   empty and the row landed.
5. *(merged into 1 — see amended spec.)*
6. **Slot/view affinity.** A serializer whose `validate` amends, whose
   `validate_list` amends again, whose `update` wraps the default, and whose
   `on_commit` records: assert the one bound view drove all four and the
   final row carries both amendments (extends `tests/list_validate.rs`
   patterns).
7. **Rolled-back mutation never reaches `on_commit`.** Re-assert under view
   scoping: view A aborts (validate_list rejection) after capture, view B
   commits in the same request; SA's `on_commit` never fires, SB's fires with
   only B's rows. (CODING-1261 lands the buffer half; this is the end-to-end
   restatement.)
8. **SDL byte parity.** `tests/hooked_mutations.rs`,
   `tests/restricted_model_mutations.rs`,
   `tests/restricted_model_set_mutations.rs`, `tests/selective_mutations.rs`
   pass with registrations migrated and *zero* expected-SDL changes.
9. **Uniform lookup rule.** One entity, five views (generated-per-1258,
   hooked update, restricted one-row, restricted set, action), each bound to
   its own recording serializer; one request drives all five; assert five
   disjoint slot logs. On the restricted one-row path assert only
   `on_commit` attribution (its documented slot subset, CODING-1260).

## Migration inventory

Registration-call migration (add `ViewSerializers` argument, delete
`.data(Serializers::...)` request datum):

- `tests/serializers.rs`, `tests/on_commit.rs`, `tests/list_validate.rs`,
  `tests/actions.rs`, `tests/hooked_mutations.rs`,
  `tests/restricted_model_mutations.rs`,
  `tests/restricted_model_set_mutations.rs`, `tests/selective_mutations.rs`,
  `tests/field_conversions.rs`, `tests/mutation_errors.rs`,
  `tests/agent_runs_example.rs`, `tests/agent_runs_example_contracts.rs`.
- `examples/agent_runs`: move each binding to its view's registration; the
  example's directory layout should follow the spec's intended structure
  (views own their serializer bindings; genuinely shared rules under a
  `serializers/` module) so the example teaches the CDN-5 shape.

## Documentation updates (frozen until now)

- `CONTEXT.md`: glossary entries — *view* (one registered mutation field),
  *serializer binding* ((view, model) → serializer), *ViewSerializers*;
  amend *serializer* (no longer "one per entity").
- `docs/specs/CDN-4-serializers.md`: superseded-by note pointing at CDN-5 for
  selection; CDN-4's slot semantics remain authoritative.
- `docs/api.md` and README trap sections: every registration example gains
  its bindings; the `Serializers` schema-datum examples are replaced.
- ADR: one new ADR — "serializer selection is view-scoped and breaking"
  (records amendment 1's closure-capture decision and amendment 4's
  no-fallback decision; the numbering follows docs/adr).
- Migration table (CDN-4 → CDN-5): `Serializers::default().register::<A,_>(s)`
  + `.data(...)` → `ViewSerializers::default().serializer::<A,_>(s)` at each
  registrar, one row per registrar signature.

## Acceptance

- All nine (post-amendment: eight live) required tests green; full suite
  green; SDL parity byte-identical.
- No occurrence of the old `Serializers` type in code, tests, examples, or
  docs except the CDN-4 spec's historical text and the migration table.
- `examples/agent_runs` compiles and its contract tests pass with the
  view-scoped layout.
