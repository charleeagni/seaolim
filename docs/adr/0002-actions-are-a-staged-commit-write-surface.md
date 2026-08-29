# ADR 0002: Actions are a staged-commit write surface with no raw SeaORM

Status: accepted, 2026-08-29.

## Context

Generated CRUD, the hooked builders, and the restricted mutations all
share one shape: a single mutation, one open transaction, commit or roll
back. Commands do not fit that shape. The reference command (CDN-3's
launch example) is:

```text
validate input → create a durable "starting" row → commit
→ call an external system
→ update the row to its outcome → commit → return the row
```

An external call sits between two durable writes. Two transaction
designs were on the table:

1. **One held transaction** spanning the whole command, external call
   included. Atomic on paper, but it ties row locks to external latency,
   the external system cannot observe the row it is being handed (it is
   uncommitted), and a rollback after the call would erase the database
   record of a side effect that already happened — the audit trail would
   lie.
2. **A sequence of short transactions**, one per write, each committed
   before the command continues. The external system sees a durable row;
   a later failure leaves earlier stages committed and reconcilable; no
   lock outlives a single write.

Without library support, applications solved this with authored GraphQL
resolvers holding a raw SeaORM connection — repeating the transaction,
guard, filter, serializer, and error mechanics seaolim exists to own,
and bypassing all of them when the repetition was skipped.

## Decision

1. **Actions commit in stages.** An action is one published GraphQL
   mutation whose body is an application-authored async function. Every
   write it performs is a *stage*: a fresh short-lived transaction that
   runs the full seaolim write lifecycle — guards, filters, the entity
   serializer's slots, persistence, commit, post-commit observation —
   and resolves only after commit or rollback. No transaction is ever
   held across an external call.
2. **An action is not a transaction.** A failure between stages returns
   one GraphQL error and leaves earlier stages committed; the error
   carries the durable row's ID in structured extensions so callers and
   operators can reconcile. seaolim does not add sagas, outboxes,
   retries, or compensation — side-effect policy stays in application
   code.
3. **The no-raw-SeaORM boundary is part of the same decision.** Staged
   commits are only sound if every stage goes through the guarded write
   path, so the action context is opaque: action code gets typed
   argument access, scoped reads by identity, stage writes (create, or
   update through a patch that names only writable columns), and schema
   data. It never gets a `DatabaseConnection`, a `DatabaseTransaction`,
   or SQL. An action can widen the write surface only by the mutation it
   declares, never by what its body can reach.
4. Actions are the supported path for any command with more than one
   durable write or an external side effect between writes. The
   restricted mutations remain for a single prepared write; generated
   CRUD remains the default for plain entity writes.

## Consequences

- Multi-stage commands stop being a reason to hand application code a
  raw resolver; the write surface stays enumerable as declared
  mutations.
- Cross-stage atomicity is deliberately absent. Commands must be
  designed so every intermediate committed state is a valid, auditable
  state (the launch example's `starting` row), not a partial write to
  hide.
- Signals and `on_commit` fire per stage, after that stage's commit — a
  two-stage action emits two post-commit observations, and neither can
  fire for a stage that rolled back.
- Row locks last one stage, so external latency never holds database
  locks; the trade is that a crashed action leaves a committed
  intermediate row for operators to reconcile by its durable ID.
- Every stage pays full lifecycle cost (fetch, slots, commit). Fine at
  this project's scale; a bulk staged path would need its own record.
