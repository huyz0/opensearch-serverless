# 0095: Document-level security filters at the route and fails closed

**Status:** Proposed (needs an independent review before it is accepted)

## Context

Stock security enforces a role's `dls` query on every read of an index. Today a permission with `dls`, `fls` or `masked_fields` grants nothing ([ADR 0051](0051-authorization-at-the-route-by-action-table.md)), which is safe but makes such roles useless. Enforcing inside the shard readers would touch every read path, including the Java shard transport, and cost a filter cache per role.

## Decision

- **Filter at the route.** For `/{index}/_search` and `/{index}/_count` the node parses the request as usual, then replaces its query with `bool{ must: [original query], filter: [allowed] }` (the caller's own `q=` parameter and search pipelines are applied first), where `allowed` is the OR of each granting permission's dls (no filter at all when any granting permission has none). Aggregations, counts, highlights and sorts then see only allowed documents, with no change to readers.
- **Fail closed everywhere else.** Every other route, by construction: a permission with `dls` counts only under the new `Rule::Filtered`, which the two routes above use, so `_doc`, `_source`, `/_search` with no index, `_msearch`, scroll, PIT, templates, by-query writes, `_bulk` and plugin routes are `403` for an identity whose grant on the index comes only from dls permissions. An unparseable dls, an unknown variable or a filter over 64 KiB is `403`.
- **Substitution is JSON-escaped** (`${user.name}`, `${user.roles}`; user attributes are not stored, so `${user.attrs.*}` refuses), so a value cannot change the query shape.
- **FLS and masked fields stay unenforced** and keep granting nothing until slice 8b.

## Alternatives rejected

- **Filter in the reader:** correct for every path but touches every read and the Java transport; the route covers the supported paths with fail-closed refusal for the rest.
- **Filtered aliases:** needs index-level state per role, an S3 write per role.

## Consequences

- A dls role cannot use `_doc` GET or `_mget` until a later slice routes them through a filtered search.
- Cost: no store request; one parse of at most 64 KiB a request.
- Not covered, and so a known limit: queries that read other documents (`more_like_this` with document references, `terms` lookup) run against the whole index; they are not supported by this node today, and must be refused for a dls identity if they are added.
