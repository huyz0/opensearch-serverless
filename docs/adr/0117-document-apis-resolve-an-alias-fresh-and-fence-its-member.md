# 0117: Document APIs resolve an alias fresh and fence its member

**Status:** Accepted after two independent reviews, 2026-12-03. The subagents were briefed with the code and two seams, not the author's choice. Both chose the explicit `resolve` seam and asked for the bulk group key, `_index`, `_update` and `_mget` fixes, which are in.

## Context

OpenSearch Dashboards stores saved objects through the alias `.opensearch_dashboards`, and every document API naming an alias answered 404. The alias-mutations work recorded that writes must not route through the `RoutingCache` until the incarnation fence was ported. The fence (`writer/incarnation.rs`) now checks a shard's index name and uuid before every group.

## Decision

1. `Routes`, `IndexSource` and `bulk::Target` gain `resolve(name, purpose)`, called only by the document paths: bulk (and so `_doc`, `_create` and `DELETE`), `_update`, `GET` and `_mget`.
   - **A name that is an index:** it answers as `index` does.
   - **An alias:** it is read fresh from its register, never cached. It answers the member core would pick: the write index or only index for a write, the only index for a get. Otherwise it answers core's 400.
2. The member is then looked up, and fenced, exactly as an index named directly. A request carries the member's name from there on, so `_index` and forwarding name the member.
3. A data stream's name is not resolved here.

The rejected seam resolved inside `Routes::index`. That would have changed callers that must refuse an alias, could not carry core's errors, and would have keyed a member under the alias's name in the index cache.

## Consequences

- **A concrete index:** no new request or CPU.
- **Through an alias:** one register GET more per request, once per distinct name in a bulk or `_mget`, plus one alias record decode. No LIST, no PUT, nothing per member or over time.
- **A write racing an alias swap** may land on the previous member, which is still a live index, as in core. A delete and recreate of the member is caught by the fence.
- **Known gaps:** `is_write_index: false` on an alias's only index is not stored. `_update` refuses `require_alias`.
