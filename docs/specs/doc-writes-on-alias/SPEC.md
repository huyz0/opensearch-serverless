# Document writes and reads through an alias

## Serves

The "alias in a document path" gap of [compatibility](../../compatibility.md). OpenSearch Dashboards keeps its saved objects behind the alias `.opensearch_dashboards`, an alias of one index (`.opensearch_dashboards_1`). It writes, reads and updates every saved object through that alias: `PUT _doc?op_type=create`, `_create`, `GET _doc`, `_mget`, `_update` with `if_seq_no`, `DELETE`, and `_bulk` create. Searches through an alias are already served ([search-on-alias](../search-on-alias/SPEC.md)). Every document API naming the alias answers 404 `index_not_found_exception`, so Dashboards cannot store a saved object.

## Change

Decision record: [ADR 0117](../../adr/0117-document-apis-resolve-an-alias-fresh-and-fence-its-member.md).


A document API names an index. When that name is not a concrete index, the writer resolves it once as an alias. The resolution reads the alias register fresh: one register GET, never the routing cache or the index cache. It then continues down the concrete-index path for the member it picked. The member's `IndexInfo` carries the member's name and uuid. Every later step therefore runs as it does for a direct write: the incarnation fence (`Fenced::ensure(name, uuid)`), ownership, forwarding and the response's `_index`.

- **Writes** (`_doc` index and create, `_create`, `DELETE`, `_update`, and `_bulk` items of every kind) go to `AliasRecord::writes_to()`. That is the alias's write index, or its only index when it marks none, which is how core resolves a write. An alias of several indexes with no write index fails the item with 400 `illegal_argument_exception`: "no write index is defined for alias [a]. The write index may be explicitly disabled using is_write_index=false or the alias points to multiple indices without one being designated as a write index".
- **Reads** (`GET _doc`, `GET _source`, `HEAD`, `_mget` items) need an alias of exactly one index. An alias of several gives 400 `illegal_argument_exception`: "alias [a] has more than one index associated with it [x, y], can't execute a single index op". Core says the same.
- **`require_alias=true`** is accepted for a name that resolved through an alias. It is still refused for a concrete index.
- **Data streams** keep today's answer. A data stream's document writes need `op_type=create` rules and backing-index rollover, which are out of scope.
- **A name a concrete index answers** never reaches the alias step. Its requests and CPU are unchanged.

### Seam

Two options were weighed.

- **A. Resolve inside `DescriptorRoutes::index`.** `Routes::index(name)` would answer the member's `IndexInfo` for an alias. Every caller would gain alias support implicitly: bulk, get, update, refresh, split, maintenance, forwarded gets, proactive opens, prepare. This is the smallest diff. However, it changes callers that must not accept an alias (`_split`, maintenance, `prepare`'s uuid check). It also cannot carry core's two distinct errors, because `index` returns an `Option`. Finally, the index cache's `keep(name, info)` would key a member under the alias's name unless it is special-cased.
- **B. An explicit `resolve(name, purpose)` beside `index`.** `Routes` and `IndexSource` (`oss-node`) and `bulk::Target` (`oss-writer`) gain `resolve(&self, name, Purpose::{Write, Read}) -> Result<Option<IndexInfo>, Exception>`, which by default is `Ok(self.index(name))`. `DescriptorRoutes` implements it with the same one register read `index` makes. An `Index` target is the index. For an `Alias` target it picks the member as above, then looks the member up through `index`, which hits the index cache or costs one GET. Only the document paths call `resolve`: `bulk::run` (and so `_doc`, `_create` and `DELETE`, which run as one-item bulks), `_update`, and `GetService::fetch_refreshing` (and so `GET` and `_mget`). Every other caller keeps `index` and answers for an alias exactly as today.

**Chosen: B**, after two independent reviews. It keeps the alias step to the document APIs that need it and gives core's errors. It also leaves the index cache untouched: under A, `IndexCache::keep(name, ..)` would key a member under the alias's name and trust it for a window.

### Details the reviews required

- **One resolution per request.** `resolve` branches on the single `DescriptorStore::resolve` result rather than calling `index` and then reading again.
  - A bulk keeps a `Result` for each distinct name, so an alias that fails is not read again for every item.
  - `_mget` keeps a memo for each request, so K items naming one alias cost one alias read.
  - `_update` resolves once and passes the member's name into the bulk item it runs. A swap between its read and its write therefore cannot read one member and write another.
- **`_index` names the member.** After resolving, the bulk sets the item's index to the member's name, and the `_update` noop answer uses the member's name too.
- **`require_alias`** is accepted when the resolved name differs from the one asked. `_update` keeps refusing `require_alias` in its body check, as today. That is a separate gap.
- **A missed override shows as a 404 in the tests.** `Routes`, `IndexSource` and `bulk::Target` default `resolve` to `index`, because about thirty test doubles implement them and know no alias. Every production implementation overrides it: `DescriptorRoutes`, `ClusterRoutes` over it, and `RoleTarget`. The tests run on a booted node through `ClusterRoutes`, so a missed override fails them with a 404.
- **A bulk keeps a resolved alias's index under the index's own name too,** because the bulk keys its shard groups and refreshes by that name.
- **The `terms` lookup** (`GetService::source`) reads through an alias as `GET _doc` does, because it shares the same fetch.
- **A data stream** is a `Target::Alias` with `data_stream` set. It is checked explicitly and keeps today's 404.
- **Known gap:** `is_write_index: false` on an alias of one index is not stored (`alias_route/change.rs` drops it). A write through such an alias therefore goes to its only index, where core refuses it.

### The incarnation-fence constraint

The [alias-mutations](../alias-mutations/SPEC.md) work recorded that writes must not route through the `RoutingCache` until the incarnation fence was ported. That fence is now in place (`writer/incarnation.rs`, checked in `WriterRole::group_admitted` before every group).

This design keeps both halves of the constraint:
- **The alias is read fresh on every request** (once per distinct name in a bulk). It is never cached, so an alias swap is seen by the next request.
- **The member is fenced exactly like a direct write,** because the write carries the member's own name and uuid.

A write racing an alias swap may land on the previous member. That member is still a live index, and core has the same race: a write is routed on the cluster state it saw. A write racing a delete and recreate of the member is caught by the fence, as for a direct write.

## Acceptance criteria

- AC-1: Through an alias of one index, `PUT /{alias}/_doc/{id}?op_type=create`, `PUT /{alias}/_create/{id}`, `POST /{alias}/_doc` and `_bulk` index and create items answer what the concrete index answers, with `_index` naming the concrete index. A search of the concrete index finds the documents.
- AC-2: Through the same alias, `GET /{alias}/_doc/{id}`, `GET /{alias}/_source/{id}` and `_mget` with the alias as an item's `_index`, or in the path, answer the concrete index's documents, with `_index` naming it.
- AC-3: `POST /{alias}/_update/{id}` with `if_seq_no` and `if_primary_term`, and `DELETE /{alias}/_doc/{id}`, change the concrete index's document. A stale `if_seq_no` gives 409 as on the index.
- AC-4: For an alias of two indexes, one marked `is_write_index: true`, a write goes to the write index, and `GET _doc` gives 400 with core's "has more than one index associated with it" reason. For an alias of two indexes with none marked, a write gives 400 with core's "no write index is defined for alias" reason.
- AC-5: `require_alias=true` is accepted through an alias, and still refused on a concrete index.
- AC-6: A data stream's name keeps today's answer to a document API.
- AC-7: A bulk `update` item through an alias, and an `_update` whose alias moves between its read and its write, change one member only. The bulk item's `_index` names the member.
- AC-8: A warm write or get of a concrete index makes no object-store request more than before. A write or get through an alias costs the alias register's one GET more than the same request on the index: the failed index lookup of the alias's name is that same read. An `_mget` of K items naming one alias reads the alias once. After the alias moves to another index, the next request writes there.

## S3 request budget

- **A concrete index:** no change.
- **Through an alias:** one register GET for the alias name (the read the 404 already made), plus the member's lookup (an index-cache hit, or one GET when cold). A bulk resolves each distinct name once, and an `_mget` resolves each distinct name once per request. A cold member also costs its stripe read once per window, as a direct write does. No LIST, no PUT, and nothing that scales with members, documents or time. Dashboards writes saved objects at human rate, so this cost is negligible.

## CPU

- **A concrete index:** one more enum match on the miss path only.
- **Through an alias:** decoding one alias record (at most 64 KiB, from the buffer the lookup already reserves) per request per distinct name.

## Switch

None. It turns a 404 into an answer and adds no request or CPU to a name that already worked.

## Tests

`crates/node/tests/server/` over a booted node, through `ClusterRoutes` (AC-1 to AC-7), and an integration test reading the store meter (AC-8).
