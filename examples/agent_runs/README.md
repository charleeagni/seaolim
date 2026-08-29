# agent_runs — the CDN-3 reference action

A runnable command with two durable writes and an external side effect
between them: `launchAgentRun` creates an `AgentRun`, asks tmux for a
session, then settles the run as `running` or `failed`. Everything flows
through Seaolim: the action never touches SeaORM, every write runs the
entity's serializer, and the run's only write path is the action itself.

## Run it

```sh
cargo run --example agent_runs
```

The demo prints a successful launch, a failed launch (still a durable,
successful GraphQL result), a configuration edit that leaves history
untouched, what the fake tmux launcher observed, and the serializer
lifecycle each stage ran.

## View layout

Each mutation view owns its binding table. The two configuration views reuse
one rule from `app/serializers`, while the action keeps its serializer beside
the action code.

```text
app/
  views/
    create_launch_configuration/mod.rs
    update_launch_configuration/mod.rs
    launch_agent_run/
      mod.rs
      serializer.rs
  serializers/mod.rs
```

## Schema excerpt

```graphql
type Mutation {
  launchConfigurationsCreateOne(data: LaunchConfigurationsInsertInput!): LaunchConfigurationsBasic!
  launchConfigurationsUpdate(data: LaunchConfigurationsUpdateInput!, filter: LaunchConfigurationsFilterInput): [LaunchConfigurationsBasic!]!
  launchAgentRun(launchConfigurationId: ID!, command: String!): AgentRunsBasic!
}
```

That is the whole write surface. `AgentRun` publishes no generated
mutations, and `command` goes to tmux only — it is never stored in the run
and never returned by GraphQL.

## Launch lifecycle

```text
launchAgentRun(launchConfigurationId, command)
  │
  ├─ parse arguments; empty command → error (field: "command"), no write
  ├─ get_object(configuration)   read scope applies; missing and
  │                              out-of-scope are indistinguishable
  │
  ├─ STAGE 1 ──[ transaction ]─────────────────────────────────────────┐
  │    entity guard → field guards → validate() (snapshot + stamps)    │
  │    → validate_list() → create() around the default insert          │
  │    → COMMIT → on_commit(starting)                                  │
  │  ────────────────────────────────────────────────────────────────┘
  │
  ├─ tmux.start(run_id, command)   NO transaction open (ADR 0002);
  │                                the fake launcher re-reads the run
  │                                over an independent connection to
  │                                prove the commit
  │
  ├─ STAGE 2 ──[ fresh transaction ]───────────────────────────────────┐
  │    full lifecycle again (stricter than DRF: a second save        │
  │    revalidates) → status running+tmux_id, or failed+reason         │
  │    → COMMIT → on_commit(running|failed)                            │
  │  ────────────────────────────────────────────────────────────────┘
  │
  ├─ tmux ok      → return the running run
  ├─ tmux failed  → return the failed run (a GraphQL success)
  └─ stage 2 cannot commit → GraphQL error with extensions
                             { agent_run_id: <durable id> }; the
                             starting row stays for reconciliation
```

Run statuses: `starting → running` or `starting → failed`. Once a run is
`running` with a tmux id, the serializer's list-level validate rejects any
transition away from it.

## Django/DRF mapping

| Django / DRF | Here |
| --- | --- |
| `ViewSet` custom action (`@action`) | the `LaunchAgentRun` view registered via `register_action` |
| `self.action` | `CurrentAction::get()`, read by the entity guard and serializer slots |
| `self.get_object()` | `ctx.get_object::<launch_configurations::Entity>(id)` — scoped, existence-hiding |
| `self.get_serializer(data=...)` | `ctx.get_serializer(active_model)` — create stage |
| `self.get_serializer(instance, data=..., partial=True)` | `ctx.get_serializer_for(instance, patch)` — update stage |
| `serializer.save()` | `BoundSerializer::save()` — one call, one committed stage |
| `Serializer.validate()` | `AgentRunSerializer::validate` — snapshot rules, timestamp stamps |
| `ListSerializer.validate()` | `AgentRunSerializer::validate_list` — the transition rule |
| `Serializer.create()` / `.update()` with `super().create()` | `create()`/`update()` slots around `DefaultCreate`/`DefaultUpdate` |
| `transaction.on_commit(...)` | `Serializer::on_commit`, once per committed row |
| permission class | `entity_guard`, blocking runs outside `launchAgentRun` or for unauthorized callers |
| queryset scoping (`get_queryset`) | `entity_filter`, restricting configurations to the caller's workspace |

One place the example is deliberately stricter than DRF: calling `save()`
twice on a DRF serializer reuses the already-validated data, while here
every `save()` is an independent stage that re-runs the entire lifecycle.
The second write of a command is exactly as protected as the first.

## Caveat: create-first is not retry idempotency

Committing the `starting` row before calling tmux buys **auditability**
(every launch attempt is durable, even when tmux fails) and **per-execution
at-most-once** (a given run row triggers at most one tmux call — a failed
outcome stage never retries tmux). It does **not** deduplicate client
retries: a caller that reissues `launchAgentRun` after an error or timeout
gets a second run row and a second tmux session. A production launch
protocol that needs retry idempotency must add its own key (for example a
client-supplied idempotency token with a unique index). This example
demonstrates the action mechanics, not a production launch protocol.
