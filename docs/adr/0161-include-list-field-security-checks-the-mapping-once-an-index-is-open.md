# 0161: Include-list field security checks the mapping once an index is open

**Status:** Accepted after independent review, 2026-12-07

## Context

[ADR 0097](0097-field-level-security-by-exclude-list-hides-source-and-refuses-references.md) hides fields by an exclude list of plain names and refuses a request that names one. An include list (`fls: ["name","addr.*"]`) hides every field it does not show, and those names are known only from the index mapping. The security view is made before any index is open (`ReadScope::scope`), and opening a shard there would lose the cold-read batching the plan does and could add store requests.

## Decision

Reviewed by three independent reviewers; the choices were an allowlist of structural keys at request time, enforcing in the reader at field resolution, and resolving hidden fields from the mapping after the open. The majority chose the mapping.

- **Rules.** An `fls` entry `~x` hides, any other entry shows only; `*` and `?` work in both; one permission may hold both (shown = includes less excludes). The granting permissions of a read give the union of what each shows ([`union_fields`](../../crates/coordinator/src/security/authz.rs)): a permission with no `fls` shows all; include-only lists union; hiding-only lists hide what all of them hide (plain names intersect exactly, unequal patterns are not granted); an include role beside a hiding role, or a mixed list beside another role, is not granted, since one include list or one hiding list cannot say it exactly. Masked fields still must agree.
- **Source.** The view's include list is a second filter pass after the request's own `_source` includes and excludes, so the request narrows but never widens it. Hiding entries join the excludes as before, patterns now allowed.
- **References.** `ReadView::check` records every key and string of the body and the field parameters (deduplicated) as a `FieldGuard` on the request's source filter. The reader checks it against the mapping of each index at the one shard-search entry (`search_at_effort`): the hidden fields are the mapped fields the include list does not show; a token naming one, a parent or child path or subfield of one, or a wildcard that could stand for one, is `403`. An unmapped name passes (it holds no values); a long wildcard is refused; a hidden field named like a query keyword is refused, which an allowlist could not do. The `RETURNING` keys and the `q` parameter stay refused while any field is restricted.
- **Routes.** A route that cannot carry the view (get, mget, `_msearch`, scroll, termvectors, plugin searches) refuses an include list, as it refuses hidden and masked fields.

## Alternatives rejected

- An allowlist of structural keys at request time: it cannot tell a field from a keyword, so a hidden field named `filter` or `value` leaks.
- Opening the shards in `scope`: serial depth and lost read-ahead on the cold path.
- Enforcing at every field resolution in the reader: exact, but touches every query, sort and aggregation path.

## Consequences

CPU only: mapped fields (at most 1,000) times the request's distinct names, once per shard search of an include-list caller, nothing for others; no store request. An alias is hidden when its own name or its target is not shown, and every `copy_to` target is hidden (its values come from fields the view cannot tell apart), so an include-list caller cannot query one. Roles that show different fields must also carry the same `dls`: otherwise the union of fields and the union of queries would show a document's fields the role that matched it does not, and the read is not granted. A request holds at most 4,096 distinct names; one more is refused. Limits: a request over many shards repeats the check per shard, and a request that names a parent object of a partly shown object is refused rather than narrowed. A forwarded multi-node search relies on the source filter reaching the shard as the masked view does.
