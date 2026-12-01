# 0097: Field-level security by exclude list hides the source and refuses references

**Status:** Accepted after independent review, 2026-12-01

## Context

Stock field-level security removes fields from what a role can see: hits, queries, sorts and aggregations all behave as if the field did not exist. This node serves hits from stored `_source` and has no per-role view of the index, so a hidden field can leak by two routes: through the returned source, and through any request that mentions the field (a term query is an oracle for its values, a sort or aggregation reveals order and buckets).

## Decision

- **Hide in the source.** The hidden fields join the request's `_source` excludes, applied by the reader's existing filter, whatever `_source` the caller asked for.
- **Refuse references, fail closed.** A request that names a hidden field in any key or string of its body or in the URL parameters that carry fields (`q`, `df`, `sort`, `_source*`, `docvalue_fields`, `stored_fields`), as the field, a parent path or a child path, is `403`. A `query` string mentioning the field name is `403` (this refuses `query_string` text and `match` text that merely contain the name: accepted, the safe side). Features that return values by another route are `403`: `fields`, `docvalue_fields`, `stored_fields`, `script_fields`, `script`, `runtime_mappings`, `highlight`.
- **One answer per read.** Granting permissions must carry the same exclude list, since one read carries one view; different lists are `403`, like different `dls` filters ([ADR 0095](0095-document-level-security-filters-at-the-route-fail-closed.md)). `dls` and `fls` on one permission both apply.
- **Only exclude lists.** An include list needs the index's field set to know what is hidden, and masked fields need a rewrite of the returned source; both keep granting nothing until 8c.

## Alternatives rejected

- **A per-role reader view that removes the fields:** the stock behaviour, but it touches every read path and the Java shard transport.
- **Scanning only the typed query tree:** the tree has an opaque variant for most query kinds, so a scan over the recorded tokens is the one place every name can be seen.

## Consequences

- A visible-field search works; a search that mentions a hidden field name anywhere is refused rather than answered as "no such field".
- Cost: no store request; one pass over the recorded body, at most the body limit.


## Review additions

- Queries that can search every field (`query_string`, `simple_query_string`, `multi_match`, `more_like_this`, `wrapper`, `template`) and the URL parameter `q` are refused while any field is hidden.
- An exclude entry containing `*` or `?` grants nothing; the wildcard check on requests is iterative, bounded by pattern times text.
- Limit: `copy_to` targets and field aliases that point at a hidden field are not resolved; an index using them should not rely on exclude lists (an include-list and mapping-aware design is 8c).
- `inner_hits`, `top_hits`, `collapse`, `explain`, `suggest`, `rescore`, `pit` and `scroll` are refused while any field is hidden: `top_hits` and `inner_hits` carry source filters of their own, which the top-level exclude does not reach, so a `top_hits` aggregation returned a hidden field raw (found in the slice 8c review).
