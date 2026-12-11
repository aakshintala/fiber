# 11. Classify event kinds by section

Date: 2026-12-02

## Status

Accepted. Settled by [#4970](https://github.com/aakshintala/fiber/issues/4970).

## Context

The event contract lists each `EventKind` in `docs/events.md`, “Kinds”. Consumers that act on several kinds need a stable way to group related kinds without weakening the exhaustive event folds.

## Decision

`contract::events::EventKind::section()` classifies each known kind into the section that documents it. Each `Section` variant carries a closed, section-local enum containing only the kinds in that section. An unknown name remains `EventKind::Unknown` and classifies as `Section::Unknown`.

Folds keep exhaustive matches over the full `EventKind` list. A site acting on multiple kinds binds its section-local enum and matches it exhaustively. A site acting on one kind uses `==` or `if let`. A site that does not act on a section may use `Section(_)`.

A site acting on a section binds its local enum and matches it in its own `match`, where the workspace’s denied wildcard lints enforce exhaustiveness; a site not acting on that section may use `Section(_)`.

The `kinds!` table is the single source for each kind’s section and local enum variant. `events_tests.rs::doc_kinds` checks the full mapping, section headings and existing class and payload-key documentation against `docs/events.md`, “Kinds”.

## Consequences

A section’s membership is closed and visible to the compiler. Adding or moving a documented kind requires a corresponding table and local-enum change, and the contract test detects a mismatch. Adding a section requires four edits: a `Section` variant, a `section_kind!` table, a `section_value!` arm, and a corresponding exhaustive heading mapping in the test.

The classifier is a pure conversion in `contract`. It adds no event kinds, changes no payloads and does not migrate consumers. Later consumer changes can adopt section-local matches independently. The workspace’s denied `wildcard_enum_match_arm` and `match_wildcard_for_single_variants` lints enforce exhaustive section matches; no separate xtask check is needed.
