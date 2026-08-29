# Upstream draft: MultiLifecycleHooks drops before_active_model_save

Target: SeaQL/seaography. Status: draft, not yet filed. Reproduction lives
in this repo at `src/composed_hooks.rs` (unit tests)
(`upstream_multi_hooks_silently_drop_the_save_hook`).

## Issue text

Title: `MultiLifecycleHooks` does not forward `before_active_model_save`

`LifecycleHooksInterface` has five methods, but the
`impl LifecycleHooksInterface for MultiLifecycleHooks` in
`src/builder_context/hooks.rs` forwards only `entity_guard`,
`entity_watch`, `field_guard`, and `entity_filter`.
`before_active_model_save` falls through to the trait's default
implementation, which returns `GuardAction::Allow` and does not touch the
model.

Consequence: as soon as hooks are composed with `MultiLifecycleHooks`,
every child's `before_active_model_save` silently stops running. No error
is raised; generated create mutations proceed without the hook's
mutation or validation. A hook that stamps a tenant id or rejects invalid
rows works when registered alone and silently does nothing when a second
hook set is added.

Observed on `2.0.0-rc.9` and current `main`.

Minimal reproduction: register one hook whose
`before_active_model_save` sets a column; run a generated create-one.

- `LifecycleHooks::new(TheHook)` → column is set.
- `LifecycleHooks::new(MultiLifecycleHooks::default().add(TheHook))` →
  column is not set.

## Patch

Add to `impl LifecycleHooksInterface for MultiLifecycleHooks`, mirroring
`entity_guard`'s first-block-wins semantics; each hook sees the model as
mutated by the hooks before it:

```rust
fn before_active_model_save(
    &self,
    ctx: &ResolverContext,
    entity: &str,
    action: OperationType,
    active_model: &mut dyn Any,
) -> GuardAction {
    for hook in &self.hooks {
        if let GuardAction::Block(reason) =
            hook.before_active_model_save(ctx, entity, action, active_model)
        {
            return GuardAction::Block(reason);
        }
    }
    GuardAction::Allow
}
```

Suggested test: two composed hooks — the first mutates a column, the
second asserts it observes the first hook's mutation and blocks on a
sentinel value — executed through a generated create-one on the sqlite
example, plus the single-hook/composed-hook parity check above.

## Follow-ups worth raising in the same thread

These close the remaining write-path hook gaps (details:
`docs/seaography-drf-parity.md`):

1. Run `before_active_model_save` on the update path. Generated update
   already fetches matching rows inside a transaction; call the hook per
   row before writing, mirroring create-one.
2. Apply `entity_filter` on create (existing issue #233).
3. A per-row hook on the delete path (`delete_many` currently offers no
   lifecycle access and skips SeaORM delete callbacks).
