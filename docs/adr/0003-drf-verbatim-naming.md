# ADR 0003: DRF-verbatim naming; deviations documented and searchable

Status: accepted, 2026-08-29.

## Context

CDN-4 restructures seaolim's authoring model on Django REST Framework:
serializers own data contracts, actions own orchestration. The value of
borrowing a mature structure is that its documentation, folklore, and a
decade of Stack Overflow answers transfer — but only if the names
transfer too. Three forces pull against DRF's names:

1. **Rust idiom.** Rust would spell `validate` as a `try_`-prefixed
   fallible method, `create` as `new` or a builder, and has no `super()`
   at all. Each renaming is locally reasonable and collectively erases
   the DRF map.
2. **GraphQL vocabulary.** DRF words collide with GraphQL words:
   "field" (serializer field vs SDL field), "mutation" (DRF has none,
   GraphQL writes are nothing else), "view" (GraphQL has no views).
   Collision invites inventing neutral synonyms, which serve neither
   vocabulary.
3. **Rust's actual rules.** Some DRF spellings cannot compile — one
   trait cannot carry two methods named `validate`, and `super()` has no
   Rust equivalent — so some deviation is forced, and forced deviations
   need a policy or they become precedent for voluntary ones.

## Decision

1. **DRF's term wins, verbatim** — over Rust idiom and over GraphQL word
   collisions alike. The serializer slots are `validate`, `create`,
   `update`; the object is a serializer; the command function is an
   action; the executing action is the current action, exactly as a DRF
   `ViewSet` exposes `self.action`. Where a DRF word collides with a
   GraphQL word, prose disambiguates in place ("serializer field",
   "SDL field") rather than renaming either.
2. **Deviations happen only when Rust forces them**, and each one is
   noted in a doc comment on the deviating item that names the DRF
   original. Current deviations: list-level `validate` is
   `validate_list` (one trait, one `validate`); `super().create(...)` /
   `super().update(...)` are the consuming handles `DefaultCreate` /
   `DefaultUpdate` (Rust cannot spell `super()`).
3. **The DRF term is always searchable.** Grepping the codebase for the
   DRF name must hit the deviating item's doc comment, so a reader
   arriving with DRF vocabulary finds the Rust spelling in one search.
   Reviews treat a deviation without its DRF-naming doc comment as a
   defect.
4. Django terms are held to the same standard as DRF terms: a borrowed
   name must promise the semantics it has in Django. That is why the
   post-commit slot is `on_commit` (Django's `transaction.on_commit`)
   and never `post_save`, whose Django semantics are save-time,
   pre-commit — the wrong promise. Choosing the accurate Django term is
   compliance with this rule, not a deviation from it.

## Consequences

- Parts of the public API read as un-Rusty (`validate` returning
  `Result` with no `try_` prefix, `create` that is not a constructor).
  Accepted: the API's audience is someone porting DRF knowledge, and
  one borrowed vocabulary beats two half-vocabularies.
- Naming debates end at "what does DRF call it"; synonym drift
  ("check", "verify", "command", "handler") is rejected in review by
  pointing at this record.
- Renames follow DRF, not local taste. If DRF renames a concept, seaolim
  tracks it as a breaking change rather than diverging.
- CONTEXT.md carries the DRF-borrowed terms so the glossary, the code,
  and DRF's own docs agree on one vocabulary.
