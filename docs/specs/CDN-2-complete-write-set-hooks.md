# Complete write-set hooks for hooked mutations

## Status

Implemented. CDN-4 later made `WriteSetHook` and `ComposedWriteSetHooks`
internal machinery. Applications now author cross-row rules through
`Serializer::validate_list`, with serializers bound per view under CDN-5.
The hook-registration API and signal timing described below record the
original design. For current lifecycle order and post-commit behavior, see
the [API guide](../api.md) and [CDN-4](CDN-4-serializers.md).

## Problem statement

Seaography's row save hook sees one proposed row at a time. An application cannot use it to enforce a rule that depends on every row matched by a mutation, compare each proposed row with its previous value, or amend the matched rows as one unit. Rules such as one active sibling per parent, optimistic revision checks, and atomic reordering therefore force application teams to replace generated mutations with custom GraphQL code.

That workaround widens the hand-written write surface and repeats transaction, filtering, hook, and error behavior that the hooked builders already own. It also makes atomicity easy to get wrong because a rule may reject a mutation only after some rows have been written.

## Solution

Add a seaolim-owned write-set hook that runs once for each hooked create-one, update, or delete mutation. It receives the complete proposed write set while the mutation transaction is still open. Create entries expose the mutable ActiveModel. Update and delete entries expose both the fetched old model and the mutable ActiveModel that the builder will persist or delete.

Applications compose cross-row rules through one schema-data value. Hooks run in registration order, later hooks see earlier amendments, and dispatch stops at the first rejection. A rejection becomes a GraphQL error and rolls back the mutation. If no write-set composer is registered, the hooked builders retain their current behavior.

The feature does not change the generated GraphQL contract or the registration signatures of the hooked builders.

## User stories

1. As an application developer, I want one hook to inspect every row in a mutation, so that I can enforce cross-row invariants without writing a custom mutation.
2. As an application developer, I want a create hook to inspect and amend the proposed ActiveModel, so that create-one follows the same cross-row rule system as update and delete.
3. As an application developer, I want update entries to include the fetched model and proposed ActiveModel, so that I can compare old and new values before persistence.
4. As an application developer, I want delete entries to include the fetched model, so that I can reject a deletion based on the current row or its siblings.
5. As an application developer, I want the hook to receive the open transaction, so that any supporting reads observe the same transaction as the pending mutation.
6. As an application developer, I want to amend every proposed row before persistence, so that set-wide normalization and stamping remain atomic.
7. As an application developer, I want a hook to reject the whole write set, so that no matched row is persisted when a cross-row rule fails.
8. As an API caller, I want a rejected write set to return a clear GraphQL error, so that I know why the mutation did not run.
9. As an API caller, I want rejected mutations to roll back completely, so that I never observe a partially applied update or delete.
10. As an application developer, I want cross-row hooks to run after all row save hooks, so that they inspect the final row-level proposals rather than stale input.
11. As an application developer, I want later write-set hooks to observe amendments from earlier hooks, so that composed rules behave predictably.
12. As an application developer, I want composition to stop at the first rejection, so that later hooks cannot mutate or mask a rejected write set.
13. As an application developer, I want hook registration order to define execution order, so that dependent rules have an explicit sequence.
14. As an application developer, I want each write-set rule to live in its own hook implementation, so that rules remain reviewable and reusable.
15. As an application developer, I want one application-owned composer in schema data, so that the hooked builder registration API does not grow per-rule parameters.
16. As an application developer, I want the trait to require an explicit implementation of its hook method, so that new rule types cannot silently fall through to an allow decision.
17. As an application developer, I want typed downcasts for old models and ActiveModels, so that one hook API can serve every registered entity without changing the GraphQL schema.
18. As an application developer, I want a missing or mismatched downcast to return no typed value, so that a hook can ignore entities it does not own without panicking.
19. As an application developer, I want hooked create-one, update, and delete mutations to invoke the same write-set mechanism, so that cross-row rules do not depend on the mutation action.
20. As an existing seaolim user, I want hooked mutations to behave as before when no composer is registered, so that adopting the new release does not require a migration.
21. As an existing seaolim user, I want the GraphQL SDL to remain byte-identical, so that clients and generated types do not change.
22. As an application developer, I want the action and entity name passed to each hook, so that a composer can dispatch rules by operation and entity.
23. As an application developer, I want write-set amendments to be the values persisted by the builder, so that a successful hook has an observable effect.
24. As an application developer, I want create scoping and row save hooks to remain in force, so that adding the set-level hook does not bypass existing write protections.
25. As an application developer, I want SeaORM row behaviors to continue running on update and delete, so that existing model behavior remains intact.
26. As a maintainer, I want one generic write-set mechanism in the library, so that application code does not add one custom mutation seam per cross-row invariant.
27. As a maintainer, I want tests at the GraphQL schema boundary, so that hook order, rollback, persistence, and contract parity are checked as callers observe them.

## Implementation decisions

- Introduce `WriteSetHook` as the application extension point for cross-row rules. Its required asynchronous method receives the resolver context, entity name, operation type, open database transaction, and mutable write-set entries. It returns the existing allow-or-block guard result.
- Represent write-set entries with `WriteSetRow`. Create entries contain a mutable erased ActiveModel. Update and delete entries pair the fetched erased model with the mutable erased ActiveModel used for persistence or deletion.
- Provide typed accessors that downcast an entry's ActiveModel or old model. A type mismatch returns no value and does not panic. Create entries have no old model.
- Add `ComposedWriteSetHooks` as the only composition mechanism. The application builds it by adding hook implementations in execution order and attaches the completed composer to async-GraphQL schema data.
- Run composed hooks in registration order. Amendments remain on the shared write set and flow to later hooks. The first block result stops dispatch and its reason becomes the mutation error.
- Treat absent schema data as an empty composer. Hooked mutations continue without a write-set callback when the application has not registered one.
- Invoke the write-set hook after every matched row has passed the existing per-row save hook and before any matched row is persisted or deleted.
- Keep the hook inside the transaction opened by each hooked builder. A block aborts that transaction, including create-one.
- For update and delete, fetch all matched models first, construct every proposed ActiveModel, run per-row save hooks, and retain the old model beside each proposal until the write-set hook completes.
- Persist write-set amendments by consuming the same ActiveModels passed to the hook. Do not rebuild proposals after hook execution.
- Preserve existing hooked-builder registration interfaces. Applications opt in only by attaching the composer to schema data.
- Preserve the GraphQL SDL. The write-set hook is server behavior and adds no query fields, mutation fields, arguments, return fields, or input types.
- Keep signal timing unchanged. Signals capture row data at the earlier row save-hook point, so later write-set amendments are persisted but are not copied into the signal payload.
- Use the repository's terms "write set", "write-set hook", "hook set", "composite hook", and "hooked builder" consistently.

## Testing decisions

- Test at the generated GraphQL schema boundary. This is the highest existing seam and checks the contract that application developers and API callers observe. Tests should assert mutation responses and committed database state, not private helper calls or collection layout.
- Build a test schema with a SeaORM entity, register the three hooked builders, and attach a test composer through schema data. Existing hooked-mutation and SDL-parity tests are the prior art for this setup.
- Verify a sibling uniqueness rule against create and update. A rejected mutation must return one useful error and leave every row unchanged.
- Verify an optimistic revision rule against update. A stale proposal must fail, while a current proposal must advance the revision and persist the amendment.
- Verify a set-wide amendment over a multi-row update. Every matched row must contain the amended value in both the GraphQL result and stored state.
- Verify composition order with counting hooks. An allowing hook runs first, the first blocking hook runs second, and hooks after the block do not run.
- Verify delete entries expose every fetched old model for a multi-row delete.
- Verify create-one, update, and delete each call the set-level hook after their row save hooks and before persistence.
- Verify a block rolls back the full transaction for every supported action.
- Verify an empty composer and absent composer preserve existing mutation behavior.
- Compare schema SDL with and without registered write-set hooks. The strings must be identical.
- Keep unit tests for typed accessors only if the GraphQL tests cannot make a type-mismatch or create-without-old-model case clear. Do not duplicate behavior already proven at the schema seam.

## Out of scope

- Adding a set-level hook to Seaography's generated create-batch mutation.
- Changing generated query or mutation shapes.
- Replacing Seaography or carrying a dependency fork.
- Adding field-pathed validation errors. A blocked set returns an entity-level GraphQL error.
- Changing signal payload timing to include later write-set amendments.
- Removing the existing row save hooks, entity filters, guards, or SeaORM model behaviors.
- Converting hooked update or delete back to bulk SQL. They continue to execute one persistence statement per matched row.
- Adding application-specific cross-row rules to seaolim itself. Applications implement those rules through `WriteSetHook`.
- Creating implementation tickets as part of this specification stage.

## Further notes

The hook exists only on mutations served by seaolim's hooked create-one, update, and delete builders. Applications that expose generated create-batch must not assume the same protection applies there.

The GraphQL boundary is the single preferred test seam. It catches ordering, mutation results, transaction rollback, persistence, and SDL drift in one place. Small unit tests are useful only for erased-type access that cannot be expressed cleanly through a schema test.

This specification assumes the repository's pinned Seaography and SeaORM versions. A dependency upgrade must rerun SDL parity and review upstream mutation behavior before changing these decisions.
