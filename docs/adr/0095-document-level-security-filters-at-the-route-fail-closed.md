# 0095: Document-level security filters at the route and fails closed

**Status:** Proposed (needs an independent review before it is accepted)

## Context

Stock security enforces a role's `dls` query on every read of an index. Today a permission with `dls`, `fls` or `masked_fields` grants nothing ([ADR 0051](0051-authorization-at-the-route-by-action-table.md)), which is safe but makes such roles useless. Enforcing inside the shard readers would touch every read path, including the Java shard transport, and cost a filter cache per role.

## Decision

- **Filter at the route.** For `_search`, `_count` and `_msearch` the node rewrites the request body once, before the coordinator parses it: `bool{ must: [original query], filter: [allowed] }`, where `allowed` is the OR of each granting permission's dls (no filter at all when any granting permission has none). Aggregations, counts, highlights and sorts then see only allowed documents, with no change to readers.
- **Fail closed everywhere else.** A route that cannot carry the filter (`_doc` GET, `_mget`, `_explain`, `_termvectors`, scroll, PIT, by-query writes, `_reindex`, `_bulk`, suggest, plugin routes, shard transport) is `403` for an identity whose grant on the index comes only from dls permissions. An unparseable dls, an unknown variable or a filter over 64 KiB is `403`.
- **Substitution is JSON-escaped** (`${user.name}`, `${user.roles}`, `${user.attrs.x}`), so a value cannot change the query shape.
- **FLS and masked fields stay unenforced** and keep granting nothing until slice 8b.

## Alternatives rejected

- **Filter in the reader:** correct for every path but touches every read and the Java transport; the route covers the supported paths with fail-closed refusal for the rest.
- **Filtered aliases:** needs index-level state per role, an S3 write per role.

## Consequences

- A dls role cannot use `_doc` GET or `_mget` until a later slice routes them through a filtered search.
- Cost: no store request; one bounded pass over the body.
