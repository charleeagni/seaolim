# CDN-3: Custom command actions for Seaolim

## Status

Implemented as part of the DRF view + serializer restructuring (story
CODING-1241), delivered by story CODING-1252. Actions drive their writes
through CDN-4's serializer lifecycle. CDN-5 now selects those serializers
from the action view's bindings.

The API sketches below preserve the original design. For current Rust
signatures and registration examples, see the [API guide](../api.md)
and the runnable [agent_runs example](../../examples/agent_runs/README.md).
The pieces listed under "Deferred pieces recorded here" remain deferred.

## Decision

Add a Seaolim action registrar that lets an application register a custom
GraphQL mutation and supply one async function to orchestrate it. The
action function is Seaolim's **view**, in DRF's exact sense: a `ViewSet`
custom action that owns domain orchestration — parse arguments, load
scoped objects, obtain serializers, save, call external systems — while
the entity's serializer (CDN-4) owns every data rule. The function
receives an application-facing `ActionContext`, never a SeaORM database
connection or transaction.

Names are DRF's, verbatim, per ADR 0003: `get_object`, `get_serializer`,
`save`. Rust-forced deviations carry a doc comment naming the DRF
original.

## Problem

Seaolim makes generated Seaography mutations safe to expose, and since
CDN-4 each entity's data contract lives in one serializer. What is still
missing is the view: a command that has more than one durable write with
an external side effect between them has no supported home.
`RestrictedModelMutation::prepare` covers a single prepared write, but it
cannot model this common command shape:

```text
validate input
-> create durable row in "starting" state
-> commit
-> call external system
-> update durable row to "running" or "failed"
-> serialize and return the final row
```

Applications therefore fall back to an authored GraphQL resolver with
direct SeaORM access. That repeats the transaction, guard, serializer,
error, and output mechanics that Seaolim exists to own — and bypasses
all of them when the repetition is skipped. It is the GraphQL gap
corresponding to a DRF custom action.

## Concrete example: launch an agent run

The reference example contains two entities.

```text
LaunchConfiguration
  id
  provider
  model
  effort

AgentRun
  id
  launch_configuration_id
  provider                 # immutable snapshot at launch
  model                    # immutable snapshot at launch
  effort                   # immutable snapshot at launch
  tmux_id                  # null until tmux succeeds
  status                   # starting | running | failed
  started_at
  last_updated_at
  failure_reason           # null unless launch fails
```

The action is:

```graphql
launchAgentRun(
  launchConfigurationId: ID!
  command: String!
): AgentRun!
```

`command` is intentionally the command that the server sends to tmux.
Whether the caller may submit arbitrary commands is an application
authorization rule; the example must make that rule explicit. A
production application may instead derive the command from trusted
server-side policy.

The action's required behavior is:

1. Parse and validate `launchConfigurationId` and `command`.
2. Load the configuration with `get_object`, through the caller's read
   scope. A missing or out-of-scope configuration produces one GraphQL
   error and no run, and the error must not reveal which of the two it
   was.
3. Create an `AgentRun` with configuration snapshots, `status = starting`,
   and both timestamps set, by obtaining the entity's serializer and
   calling `save()`. That save is one stage: Seaolim runs the full write
   lifecycle — entity guard, field guards, entity filter, the
   serializer's `validate()`, list-level validate, the `create()` slot
   around its callable default, per-column conversions, commit, and
   `on_commit()` — inside one short library-owned transaction.
4. Only after that stage commits, invoke a schema-data `TmuxLauncher`
   with the durable run ID and command. No transaction is open during
   this call.
5. On success, obtain a serializer for that same run with a patch
   carrying the returned `tmux_id`, `status = running`, and a new
   `last_updated_at`, and `save()` it. That is a second full stage.
6. If tmux returns a launch failure, save a patch with `status = failed`,
   a safe failure reason, and a new `last_updated_at`, then return the
   failed run as a successful GraphQL result. The launch attempt is
   durable and auditable.
7. If the outcome stage itself cannot commit, return a GraphQL error
   carrying the durable run's ID under the stable extension key
   `agent_run_id` (the `mutation_error` builder and `error_keys` own
   that key). Do not delete the starting row or retry tmux. Operators
   reconcile that row by its ID.

The action never holds a database transaction across the tmux call, per
ADR 0002. The gaps between stages are non-transactional by design.

**Create-first is not retry idempotency.** The starting row makes every
launch attempt durable and auditable; it does not deduplicate retries. A
caller that reissues `launchAgentRun` after an error gets a second run
row. The example is a demonstration of the action mechanics, not a
production launch protocol; the example docs must carry this caveat.

## Goals

- Let application code author one view function, analogous to a DRF
  custom action, without authoring a GraphQL resolver or using
  SeaORM/SQL for reads and writes.
- Route every action-owned write through the entity's serializer, so an
  action stage obeys exactly the same guards, conversions, `validate()`,
  list-level validate, persistence slots, commit, and `on_commit()` as
  the hooked generated mutations.
- Support commands with several independently committed write stages and
  an external side effect between stages (ADR 0002's staged-commit
  contract).
- Keep side-effect policy in application code. Seaolim must not acquire
  a tmux, process, queue, HTTP, or job-runner dependency.
- Make the executing action's identity available to guards and
  serializer slots, exactly as DRF exposes `self.action`.
- Return a typed entity result through Seaography's existing output
  object machinery.
- Provide a complete runnable example under `examples/agent_runs/`.

## Non-goals

- Replacing generated CRUD. The hooked builders remain the default for
  plain entity writes; `RestrictedModelMutation` remains for a single
  prepared write.
- General distributed transactions, exactly-once external execution,
  retries, queues, sagas, or an outbox implementation (ADR 0002).
- Letting action code access a raw `DatabaseConnection`,
  `DatabaseTransaction`, or execute arbitrary SQL through this API.
- Making external calls roll back a committed database write.
- Model-less actions. Version one is model-bound: an action declares an
  entity return type and its writes go through that entity ecosystem's
  serializers. A model-less, `APIView`-style hatch (typed non-entity
  arguments and results, no bound serializer) is recorded as a later
  framework piece, not designed here.
- Declarative value rules on argument declarations (non-empty, ranges,
  formats). Version one validation is schema types plus Rust type
  conversion; value rules live in action code or serializer `validate()`
  until the deferred declaration-level design lands.
- Field-pathed GraphQL validation errors and error accumulation. Errors
  carry a `field` extension tag at most; one error ends the request.
- A generic relation-query language. Version one needs identity lookup
  and the existing scoping hooks, not arbitrary query building.

## Original public API design

These sketches record the intended semantics, names, and ownership
boundaries. The implemented registrar takes an `Action` implementation and
an explicit `ViewSerializers` table; use the API guide for current signatures.

```rust
pub struct ActionField {
    // GraphQL field name, arguments, return type, and action metadata.
}

pub struct ActionContext<'a> {
    // Opaque. No public access to SeaORM connection or transaction.
}

pub fn register_action<E, F, Fut>(
    builder: &mut seaography::Builder,
    field: ActionField,
    action: F,
)
where
    E: sea_orm::EntityTrait,
    F: for<'a> Fn(ActionContext<'a>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = seaography::async_graphql::Result<E::Model>> + Send;
```

The field declares an entity return type in v1 (model-bound only).
Registering it adds the entity output object once, just as existing
registrars do. The action returns the final saved model, which Seaolim
serializes as that object — entity-direct, never wrapped: the
payload/`userErrors` wrapper pattern is rejected for this API. Typed
non-entity return values belong to the deferred model-less hatch.

`ActionField` must provide:

- `new(name, action)` where `action` is the `OperationType` used by
  guards for action-owned writes.
- `argument(InputValue)` for GraphQL input declaration.
- `hook_owns_authorization()` for the rare action that performs its own
  concrete authorization, with the same narrowly defined meaning as the
  existing restricted-mutation option.
- A default non-null entity return. `nullable()` is allowed when a
  command can succeed without a result.

`ActionContext` must provide the following application-facing
operations:

```rust
impl<'a> ActionContext<'a> {
    // Typed argument parsing. v1 validation is the GraphQL schema type
    // plus Rust type conversion; invalid or absent required input
    // returns the normal argument error before any write. Declarative
    // value rules are deferred.
    pub fn required_id(&self, name: &str) -> Result<String>;
    pub fn required_string(&self, name: &str) -> Result<String>;

    // Schema/request data, for application adapters such as TmuxLauncher.
    pub fn data<D: Send + Sync + 'static>(&self) -> Result<&D>;

    // DRF get_object: read one entity through entity_guard(Read) and
    // entity_filter(Read). Absent and out-of-scope rows return the same
    // not-found error, so the response never reveals existence.
    pub async fn get_object<E: EntityTrait>(&self, id: impl Into<EntityId>)
        -> Result<E::Model>;

    // DRF get_serializer(data=...): bind the entity's registered
    // serializer to a proposed new row. save() performs a create stage.
    pub fn get_serializer<E: EntityTrait>(
        &mut self,
        proposed: E::ActiveModel,
    ) -> BoundSerializer<'_, E>;

    // DRF get_serializer(instance, data=..., partial=True). Rust-forced
    // deviation per ADR 0003: Rust has no overloading, so the
    // instance-bound form gets its own name; the doc comment names the
    // DRF original. save() performs an update stage.
    pub fn get_serializer_for<E: EntityTrait>(
        &mut self,
        instance: E::Model,
        patch: impl Patch<E>,
    ) -> BoundSerializer<'_, E>;
}

impl<'a, E: EntityTrait> BoundSerializer<'a, E> {
    // DRF serializer.save(): dispatches to the serializer's create()
    // or update() slot by whether an instance is bound. One call is one
    // stage — a fresh short library-owned transaction running the full
    // write lifecycle; it resolves only after commit or rollback.
    pub async fn save(self) -> Result<E::Model>;
}
```

`Patch` is deliberately narrower than arbitrary application code. It may
set only explicitly named writable columns. Seaolim performs field
guards for those columns and folds the patch into a scoped, freshly
fetched row, so an action cannot smuggle an arbitrary write past field
guards. The implementation may use typed closure builders instead of the
shown trait if that produces a sounder Rust API; it must preserve the
same no-raw-SeaORM guarantee for action authors.

### The current action

Before any guard runs, Seaolim inserts a `CurrentAction` value into the
request data, carrying the executing action's name. Entity guards, field
guards, and every serializer slot can read it — DRF-verbatim
`self.action` — so a rule can vary by which action is driving the write.
The launch example uses it to permit `AgentRun` creation only through
`launchAgentRun` while publishing no generated `AgentRun` mutations.

## Action lifecycle contract

For an action registration, Seaolim must:

1. Build a dynamic GraphQL mutation field with declared arguments and
   entity return type.
2. Insert `CurrentAction` into request data, then run `entity_guard` for
   the action's declared operation before invoking the application
   function, unless `hook_owns_authorization()` was chosen.
3. Invoke the function with a request-bound `ActionContext`.
4. Treat each `save()` as one stage (ADR 0002): a fresh short
   library-owned transaction that commits or rolls back before the call
   resolves. Nothing is transactional between stages, and no transaction
   is ever held across application code between saves.
5. For each stage, run the entity's full serializer lifecycle in CDN-4's
   fixed order: entity guard, field guards, entity filter, per-row
   `validate()`, list-level validate, the `create()`/`update()` slot
   around its callable default (guardrail included), commit, then
   `on_commit()` per affected row. An update stage scopes its fetch with
   `entity_filter(Update)` and folds the patch before `validate()`.
6. Apply the serializer's field declarations on every stage: per-column
   input/output conversions execute through Seaography's
   `TypesMapConfig` underneath, identically to the hooked builders. An
   action-owned write must never bypass a column conversion; this
   guarantee is normative and carries its own test requirement below.
7. If any stage errors, stop the function and return one GraphQL error.
   Earlier committed stages remain committed.
8. Serialize only the `Model` returned by the action function, through
   the entity's output object. Do not expose implementation types,
   active models, transactions, or the action context.

Post-commit observation is per write, not per command: each committed
stage delivers `on_commit()` (riding the per-request `SignalBuffer`) for
its rows. The launch example therefore produces exactly two post-commit
observations — one for the create stage, one for the outcome stage — and
no command-level event exists or is planned.

### Actions exceed DRF: every save re-runs the lifecycle

In DRF, calling `save()` twice on one serializer instance reuses the
already-validated data — validation ran at `is_valid()`, and a second
save skips it. Seaolim is deliberately stricter. Each `save()` is an
independent stage with a fresh transaction, and the full lifecycle —
guards, conversions, `validate()`, list-level validate, persistence
slot, `on_commit()` — re-runs for every stage. A two-stage action gives
the serializer two complete chances to reject, and a rule added to the
serializer later automatically covers every stage of every action. This
is the point of routing actions through serializers: the second write of
a command is exactly as protected as the first, which DRF does not
promise.

## Example registration

The runnable example should be close to this shape:

```rust
register_action::<agent_runs::Entity, _, _>(
    &mut builder,
    ActionField::new("launchAgentRun", OperationType::Create)
        .argument(id_argument("launchConfigurationId"))
        .argument(string_argument("command")),
    |mut ctx| async move {
        let configuration_id = ctx.required_id("launchConfigurationId")?;
        let command = ctx.required_string("command")?;
        if command.trim().is_empty() {
            // v1 has no declarative value rules; the view owns this check.
            return Err(mutation_error("command must not be empty")
                .extension(error_keys::FIELD, "command")
                .into());
        }

        let configuration = ctx
            .get_object::<launch_configurations::Entity>(configuration_id)
            .await?;

        let run = ctx
            .get_serializer::<agent_runs::Entity>(new_starting_run(&configuration))
            .save()
            .await?;

        let launcher = ctx.data::<TmuxLauncher>()?;
        let outcome = match launcher.start(&run.id, &command).await {
            Ok(tmux_id) => RunPatch::running(tmux_id),
            Err(error) => RunPatch::failed(error.safe_message()),
        };

        let run_id = run.id.clone();
        ctx.get_serializer_for::<agent_runs::Entity>(run, outcome)
            .save()
            .await
            .map_err(|error| error.extension(error_keys::AGENT_RUN_ID, run_id))
    },
);
```

The example must inject a fake `TmuxLauncher`, not invoke real tmux. It
must register the `AgentRun` and `LaunchConfiguration` serializers
(field declarations, `validate()`, persistence slots wrapping their
callable defaults, list-level validate, `on_commit()`), selective
generated mutations for `LaunchConfiguration`, and hooked builders where
those operations are exposed. This exercises every CDN-4 primitive from
an action without making a real process part of the test suite. The
example is demonstration only; its docs must state the create-first ≠
retry-idempotency caveat.

## Required validation and authorization behavior

- `command` must be non-empty after trimming. The view returns an error
  before loading the configuration or creating a run when it is empty.
  (Deferred declaration-level value rules would later move this to the
  argument declaration; v1 authors it in the view.)
- `get_object::<launch_configurations::Entity>` must apply read scope.
  The error for an unauthorized ID must be indistinguishable from the
  error for a nonexistent one.
- The example must use an entity guard, reading `CurrentAction`, to
  permit `AgentRun` creation only through the `launchAgentRun` action
  and only for an authorized caller.
- The `AgentRun` serializer must stamp `started_at` and
  `last_updated_at` on create and refresh `last_updated_at` on update —
  in `validate()` or by wrapping the callable default in
  `create()`/`update()`, whichever the rule needs.
- The `AgentRun` serializer's list-level validate must reject an invalid
  run transition. At minimum, it must reject a transition away from
  `running` after a `tmux_id` is set, except to an explicitly allowed
  terminal state if the example adds one.
- The launch configuration's provider, model, and effort must be copied
  into the run. Editing a configuration later must not alter historical
  runs.
- The command itself must not be returned by GraphQL or stored in the
  run in the reference example.

## Failure semantics

| Event | Required result |
| --- | --- |
| Invalid input (absent argument, schema/Rust type mismatch, empty command) | GraphQL error; no database write; no tmux call. |
| Configuration missing or out of scope | One not-found GraphQL error that hides which case occurred; no database write; no tmux call. |
| Starting-stage save rejected (guard, `validate()`, list-level validate, persistence slot, or forgotten-default guardrail) or commit fails | GraphQL error; that stage rolls back; no tmux call. |
| Tmux launch succeeds | Second stage commits `running` with `tmux_id`; return that row. |
| Tmux launch fails | Second stage commits `failed` with a safe reason; return that row as a successful GraphQL result. |
| Outcome stage rejected or fails to commit | GraphQL error with `agent_run_id` in error extensions (via the `mutation_error` builder and `error_keys`); the starting row stays committed; no second tmux call; no deletion. |
| `on_commit()` or signal delivery fails after a stage commits | Preserve the committed row. Document and test the chosen error behavior; the failure must never cause tmux to run twice. |

## Required tests

Tests must execute the GraphQL schema, not private action helpers.

1. Successful launch returns `status: running`, the expected
   configuration snapshot, tmux ID, and timestamps. The fake launcher
   sees exactly one call with the generated run ID and command.
2. A tmux failure returns `status: failed`, no tmux ID, and a safe
   reason. The database contains exactly one run and the fake launcher
   was called once.
3. An empty command produces one error tagged `field: "command"`, no
   run, and no launcher call.
4. A missing configuration and an out-of-scope configuration produce
   byte-identical not-found errors, no run, and no launcher call.
5. An entity-guard or serializer `validate()` rejection on the create
   stage produces one error, no run, and no launcher call.
6. The create-stage commit is observable to the fake launcher: the test
   launcher reads the run through an independent database connection
   before returning, proving the staged-commit contract.
7. A failure to settle the outcome leaves the starting row durable,
   returns an error carrying `agent_run_id` in its extensions, and calls
   the launcher once.
8. Each of the action's two stages runs the full serializer lifecycle in
   CDN-4's fixed order — `validate()`, list-level validate, the
   persistence slot with its callable default, `on_commit()` — verified
   with counting slots, and exactly two post-commit observations occur
   per successful launch (per-write, no command-level event). This pins
   the stricter-than-DRF second-save behavior.
9. A serializer-declared per-column conversion round-trips identically
   through an action stage and through the hooked builder for the same
   entity, proving action writes execute the same `TypesMapConfig`
   conversions underneath.
10. Editing the configuration after a successful launch leaves the run's
    provider, model, and effort unchanged, and the example's SDL exposes
    only the intended mutations — in particular, no generated `AgentRun`
    create/update/delete fields.
11. Existing library tests continue to pass. Add focused tests for
    argument parsing, `get_object` scoping, `CurrentAction` visibility
    to guards and serializer slots, stable error-extension keys, and
    output SDL.

## Documentation and migration

- Add `examples/agent_runs/README.md` with a run command, schema
  excerpt, lifecycle diagram, a Django/DRF mapping table, and the
  create-first ≠ retry-idempotency caveat.
- `CONTEXT.md` already carries **action**, **stage**, **patch**, and
  **current action**; keep them in step with the final API.
- Update the root README to describe actions as the supported
  custom-command path, distinct from generated CRUD and restricted
  mutations, with serializers owning the data rules either way.
- Document that `RestrictedModelMutation` remains for a single prepared
  write; application code that needs several committed stages should
  migrate to an action.
- No existing public API may change behavior. Relative to CDN-4's
  post-breaking-change surface, this is additive.

## Deferred pieces recorded here

- **Model-less actions**: an `APIView`-style hatch with typed non-entity
  arguments and results and no bound serializer. A later framework
  piece; nothing in this design may preclude it.
- **Declarative argument value rules**: non-empty, ranges, formats on
  the argument declaration. Until designed, value rules live in view
  code or serializer `validate()`.
- **Error accumulation** and field-pathed validation errors: one error
  ends the request in v1; extensions carry at most `agent_run_id` and a
  `field` tag through the stable `error_keys` names.
- **Typed non-entity return values / result unions**: the registrar
  returns only an entity model until the lifecycle semantics are proven.

## Open implementation details that do not change the contract

- The implementation may begin with scalar argument helpers (`ID`,
  `String`, integer, boolean) and add typed input-object decoding later.
- `Patch` may be a trait or typed closure builders, provided only
  explicitly named writable columns are settable.
- The mechanism attaching `agent_run_id` to error extensions is the
  `mutation_error` builder; the stable key is owned by `error_keys` and
  pinned by tests.
