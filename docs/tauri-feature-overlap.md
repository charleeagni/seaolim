# Tauri feature overlap with Seaolim

_Checked against Tauri v2 documentation and official plugin source on 2026-09-20._

## Conclusion

Tauri overlaps strongly with the **transport and desktop runtime shell** around Seaolim, but only weakly with Seaolim's **data and domain semantics**.

If the goal is simply “let JavaScript call Rust,” Tauri already provides most of that layer: commands, argument/result serialization, asynchronous invocation, managed state, command registration, events back to the frontend, plugins, and per-window/webview capability checks. Seaolim should not independently recreate those primitives in a Tauri application.

Tauri does **not** provide the central behavior Seaolim adds above SeaORM/Seaography: generated model-aware GraphQL CRUD, serializer/view-specific validation, transaction-scoped write orchestration, data-aware authorization, persistence hooks, post-commit callbacks, or custom actions made of multiple committed write stages. Its official SQL plugin is a thin JavaScript interface to SQL through `sqlx`, not an ORM or application service layer.

A useful rough estimate is:

- Tauri covers most of the generic JS-to-Rust adapter layer.
- Tauri covers a small part of the overall Seaolim feature set—roughly 2–3 of the 10 capability areas below, plus partial primitives for several others.
- Seaolim remains useful if its purpose is the policy-governed data mutation pipeline. It is much less useful if it is also carrying a custom IPC/runtime abstraction that Tauri can own.

## Capability-by-capability comparison

| Capability | Tauri v2 core / official plugins | Overlap with Seaolim | Assessment |
| --- | --- | --- | --- |
| JavaScript-to-Rust command exposure | `#[tauri::command]`, `generate_handler!`, and frontend `invoke()` handle arguments, results, errors, async calls, and Serde conversion. | Replaces a custom JS/Rust RPC bridge or thin command wrappers. | **High overlap** for transport. Tauri does not create domain commands or CRUD behavior. |
| Application state/context | `Builder::manage` and `tauri::State<T>` inject shared state into commands; `AppHandle` and window handles are also injectable. | Can hold a SeaORM connection, a Seaolim service, identity/session data, or configuration. | **High overlap** for dependency storage/injection; no request-specific domain context model is generated. |
| ORM / GraphQL CRUD generation | Core Tauri has none. The official SQL plugin exposes SQL strings through `execute` and `select`, plus connection loading/closing and migrations. | Seaolim/Seaography supplies entity-aware GraphQL operations, filters, relations, and mutations. | **No meaningful overlap.** Raw SQL access is a lower layer. |
| Transactions | Tauri core has no database transaction abstraction. The official SQL plugin's public JS class exposes `load`, `get`, `execute`, `select`, and `close`; it does not expose a transaction object/API. Its documented migrations are transaction-wrapped. | Seaolim coordinates application writes in transaction boundaries, including validation and hooks around persistence. | **No overlap for application transactions.** Migration atomicity is unrelated. A Rust command can of course use SeaORM/sqlx transactions internally. |
| Validation and serializers | Tauri deserializes command inputs with Serde and serializes return values. This checks payload shape/types at the IPC boundary. | Seaolim serializers define writable fields, transform data, validate individual and complete write sets, and shape domain output. | **Low overlap.** Serde conversion is transport parsing, not domain validation or serializer policy. |
| Authorization / guards | Tauri v2 Runtime Authority and capabilities decide whether a window, webview, or origin may invoke a command; permissions may carry static scopes. | Seaolim/Seaography guards can decide whether the current principal may perform an operation or access particular data. | **Partial but different.** Tauri is an IPC allowlist/security boundary; it does not supply row-, entity-, field-, or business-rule authorization. Use both layers when needed. |
| Lifecycle hooks | Tauri application/plugins have setup, navigation, webview-ready, event-loop, and drop hooks. | Seaolim persistence hooks run around a model/data operation. | **Names overlap, semantics do not.** Tauri hooks concern application/webview/plugin lifecycle, not before/after create/update/delete behavior. |
| Post-commit events/callbacks | Tauri can emit events from Rust to JavaScript. Events are asynchronous, JSON-only, and have no return value. | Seaolim can defer callbacks until a successful database commit, so observers never see rolled-back work. | **Primitive only.** Tauri transports an event but does not know when a domain transaction committed or guarantee commit-aware delivery. Seaolim must decide when to emit. |
| Selective command/action exposure | Commands must be registered in `generate_handler!`; Tauri capabilities and permissions can further restrict commands by window/webview/origin. App commands are allowed to registered windows by default unless an app manifest opts them into the capability system. | Seaolim decides which generated mutations/actions exist for a view/schema. | **Partial.** Tauri controls frontend reachability of command names; Seaolim controls the data API and its model/action semantics. |
| Custom multi-stage actions | A Tauri command is arbitrary sync/async Rust, so it can call any custom service and return a result. | Seaolim defines action stages and their write/commit sequencing, including independently committed stages. | **Low overlap.** Tauri supplies the entry point; the sequencing, transaction boundaries, validation, and failure semantics remain application/Seaolim code. |

## What Tauri can remove from a Seaolim-to-JavaScript integration

A Tauri-specific integration can stay thin:

1. Put the Seaolim/SeaORM service or connection in managed Tauri state.
2. Expose a small set of `#[tauri::command]` entry points.
3. Register only those entry points and constrain them with Tauri capabilities where different windows need different privileges.
4. Let the commands call Seaolim for serializer selection, validation, authorization, transactions, hooks, actions, and post-commit behavior.
5. Emit a Tauri event only after Seaolim reports that commit-dependent work succeeded.

That removes the need for Seaolim to own a general IPC registry, JS message protocol, global state container, or frontend event bus. It does not remove the need for Seaolim's write orchestration.

The official SQL plugin is not a substitute for this layering. Giving frontend JavaScript direct `execute` access moves validation, authorization, transaction composition, and business invariants out of the trusted Rust domain layer. It is useful for simple local data access, but it is a different architectural choice from exposing a guarded Seaolim service.

## Important distinctions

### Tauri permissions are not application authorization

Tauri's Runtime Authority checks the calling origin/window against configured capabilities before dispatching an IPC command. This is valuable defense in depth. Once a command is allowed, Tauri does not decide whether user A may edit record B, which fields may change, or whether the new values satisfy a cross-record invariant. Those checks still belong in Seaolim/application code.

### Tauri lifecycle hooks are not persistence hooks

Tauri plugin hooks observe setup, navigation, webview creation, event-loop activity, and teardown. A data hook such as “validate before update,” “run after save,” or “notify only after commit” needs visibility into the database operation and its transaction. Tauri does not provide that visibility by itself.

### Tauri events are not a transactional outbox

Tauri's event system is suitable for notifying an in-process frontend after a successful operation. It does not make event delivery atomic with a database transaction and it does not persist or retry an event after a crash. Seaolim can invoke `emit` after commit, but reliable external delivery would still require an outbox or equivalent application mechanism.

### Seaography, rather than Tauri, is the larger overlap

The repository's generated-mutation path delegates the no-serializer case to Seaography; Seaography already supplies generated GraphQL schema/CRUD facilities. That is the framework overlap worth auditing inside Seaolim. Tauri does not compete at that layer—it replaces the desktop IPC adapter around it.

## Sources

### Seaolim repository

- [Cargo manifest](../Cargo.toml) — identifies Seaolim's SeaORM/Seaography data-layer dependencies rather than Tauri dependencies.
- [Generated mutation implementation](../src/generated_mutations.rs) — shows the generated mutation path and delegation to Seaography when Seaolim-specific serializer behavior is absent.

### Official Tauri v2 documentation and source

- [Calling Rust from the Frontend](https://v2.tauri.app/develop/calling-rust/) — commands, `invoke`, Serde arguments/results, async commands, managed state, registration, and the event system.
- [`generate_handler!` API](https://docs.rs/tauri/latest/tauri/macro.generate_handler.html) — explicitly creates the handler that lets JavaScript call the listed commands.
- [Runtime Authority](https://v2.tauri.app/security/runtime-authority/) — origin/capability/permission checks before command dispatch.
- [Capabilities](https://v2.tauri.app/security/capabilities/) — window/webview command access and the default behavior for registered application commands.
- [Permissions](https://v2.tauri.app/security/permissions/) — command allow/deny declarations and scopes.
- [Plugin Development](https://v2.tauri.app/develop/plugins/) — plugin command exposure, managed plugin state, and Tauri's application/webview lifecycle hooks.
- [Calling the Frontend from Rust](https://v2.tauri.app/develop/calling-frontend/) — Rust-to-frontend events and their delivery characteristics.
- [Official SQL plugin documentation](https://v2.tauri.app/plugin/sql/) — direct SQL interface, migrations, and migration transaction guarantee.
- [Official SQL plugin JavaScript source](https://github.com/tauri-apps/plugins-workspace/blob/v2/plugins/sql/guest-js/index.ts) — the complete public `Database` surface (`load`, `get`, `execute`, `select`, `close`) and absence of a transaction API.
- [Official SQL plugin command source](https://github.com/tauri-apps/plugins-workspace/blob/v2/plugins/sql/src/commands.rs) — the Rust IPC layer delegates raw queries to database pools and manages connections/migrations.
- [Official plugins workspace](https://github.com/tauri-apps/plugins-workspace) — identifies the supported official plugin set and describes SQL as an interface to SQL databases.
