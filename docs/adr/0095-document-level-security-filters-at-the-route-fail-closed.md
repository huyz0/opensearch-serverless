# 0095: Document-level security filters at the route and fails closed

**Status:** Accepted after independent review, 2026-11-30 (findings folded in: the substitution bound, the placement of variables, and a docs fix)

## Context

Stock security enforces a role's `dls` query on every read of an index. Today a permission with `dls`, `fls` or `masked_fields` grants nothing ([ADR 0051](0051-authorization-at-the-route-by-action-table.md)), which is safe but makes such roles useless. Enforcing inside the shard readers would touch every read path, including the Java shard transport, and cost a filter cache per role.

## Decision

- **Filter at the route.** For `/{index}/_search` and `/{index}/_count` the node parses the request as usual, then replaces its query with `bool{ must: [original query], filter: [allowed] }` (the caller's own `q=` parameter and search pipelines are applied first), where `allowed` is the OR of each granting permission's dls (no filter at all when any granting permission has none). Aggregations, counts, highlights and sorts then see only allowed documents, with no change to readers.
- **Fail closed everywhere else.** Every other route, by construction: a permission with `dls` counts only under the new `Rule::Filtered`, which the two routes above use, so `_doc`, `_source`, `/_search` with no index, `_msearch`, scroll, PIT, templates, by-query writes, `_bulk` and plugin routes are `403` for an identity whose grant on the index comes only from dls permissions. An unparseable dls, an unknown variable or a filter over 64 KiB is `403`.
- **Substitution is JSON-escaped, placed and bounded:** `${user.name}` is taken only inside a JSON string and `${user.roles}` only outside one, the result is cut off at 64 KiB as it grows, and each distinct query is made once a request. Values are JSON-escaped, so a value cannot change the query shape. Only `${user.name}` and `${user.roles}` exist; user attributes are not stored, so `${user.attrs.*}` refuses.
- **FLS and masked fields stay unenforced** and keep granting nothing until slice 8b.

## Alternatives rejected

- **Filter in the reader:** correct for every path but touches every read and the Java transport; the route covers the supported paths with fail-closed refusal for the rest.
- **Filtered aliases:** needs index-level state per role, an S3 write per role.

## Consequences

- A dls role cannot use `_doc` GET or `_mget` until a later slice routes them through a filtered search.
- Cost: no store request; one parse of at most 64 KiB a request.
- Not covered, and so a known limit: queries that read other documents (`more_like_this` with document references, `terms` lookup) run against the whole index; they are not supported by this node today, and must be refused for a dls identity if they are added.


## Action-specific document reads, 2026-12-04

Accepted after two independent reviews, 2026-12-04 ([spec](../specs/security-action-scopes/SPEC.md)).
The read-scope hook must use the same action as route authorization. Search and
count use `indices:data/read/search`, explain uses `indices:data/read/explain`,
and term vectors use `indices:data/read/tv` or `indices:data/read/mtv`. Otherwise
an unrestricted search grant can replace a document action's restrictions, and
a document-action grant incorrectly depends on a separate search grant.

Pass that borrowed static action explicitly through `ReadScope`; do not parse
raw paths or add a store read, propagation mechanism or second cache. Existing
scope agreement and refusal rules remain: fields that a term-vector response
cannot protect cause a refusal. An action's missing grant does not become an
unrestricted scope. This is the project's per-action fail-closed contract; no
new stock differential recording of mixed action-specific restrictions is
claimed. Unknown or unsupported restrictions still grant nothing.


The unfiltered shard searcher also computes corpus statistics. With DLS, refuse
explain entirely, and refuse term vectors unless the input is a stored document
and both statistics flags are false. This avoids whole-shard statistics in a
restricted response and makes no new S3 request. Artificial-document analysis
under DLS is refused explicitly. Multi term-vector items inherit the same check,
including their per-item options. The safe alternative to these refusals is a
future bounded filtered-statistics implementation, not silently ignoring DLS.
