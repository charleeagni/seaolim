# ADR 0004: Serializer selection is view-scoped and breaking

## Status

Accepted.

## Context

CDN-4 selected one serializer by model type from schema data. That forced all
mutation fields over a model to share one contract. It also made a custom
action, a generated update, and a restricted field compete for the same
binding even when they expose different inputs and enforce different rules.

A view is one registered GraphQL mutation field. The field name is known when
its resolver closure is built. Concurrent requests do not need mutable ambient
state to identify that view.

## Decision

Every registrar receives a `ViewSerializers` table for that view. Serializer
selection uses the pair of the resolver's captured view identity and the model
type.

The resolver closure captures its view identity and immutable bindings at
registration. Seaolim does not use request data, task-local state, or
`OperationType` to select a serializer.

An unbound `(view, model)` pair uses the plain write path. It never falls back
to a binding from another view.

This is a breaking change. The model-only registry and schema-data lookup are
removed without a compatibility period.

## Consequences

- Two views over one model may bind different serializers without leaking
  slot calls or post-commit rows across views.
- One serializer type may be bound to several views explicitly.
- Actions may bind serializers for several model types in one view.
- Every existing registration must pass bindings, including an empty table
  for a plain write path.
- The selected view remains attached to buffered rows through commit delivery.
