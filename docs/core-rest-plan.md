# Core OpenSearch REST compatibility delivery plan

## Scope and evidence

The baseline is serverless `f2015f197` and [OpenSearch 3.10 at 8f41a7a](https://github.com/opensearch-project/OpenSearch/tree/8f41a7a09efd4fc25dfb52f8fa392a1bb930c260/rest-api-spec/src/main/resources/rest-api-spec/api).
The [previous sweep](core-rest-sweep.md) records completed work. This pass
compares core REST specifications and inspects selected handlers. It excludes
plugin APIs. A matching path does not establish parity for methods, roles,
parameters, permissions or responses.

| Inventory measure | Count |
| --- | ---: |
| API specs excluding the common parameters file | 168 |
| Path entries / method entries before deduplication | 268 / 326 |
| Distinct path strings / normalized paths | 218 / 217 |
| Normalized paths with a literal in node source | 166 |
| No matching literal / affected specs / associated method entries | 51 / 38 / 60 |

The two node placeholders `/_nodes/{metric}` and `/_nodes/{node_id}`
collapse to one shape. The comparison includes strings in tests and help
text and misses routes assembled at runtime. Treat the 51 as investigation
candidates. The number is not an endpoint failure count.

## Delivery boundary

[The dependency update](https://github.com/huyz0/opensearch-serverless/pull/2116)
pinned Lucene at e67f220b2. [Named field capability requests](https://github.com/huyz0/opensearch-serverless/pull/2117)
covered items 1–4. The [bounded REST options](specs/core-rest-options/SPEC.md)
cover the portions of 5–12 below that reuse existing reads. The original
inventory counts remain a baseline. Items 13 and 14 add explicit catalog pages for five of those shapes and related aliases.

## Named field capabilities

Evidence comes from [RestFieldCapabilitiesAction](https://github.com/opensearch-project/OpenSearch/blob/8f41a7a09efd4fc25dfb52f8fa392a1bb930c260/server/src/main/java/org/opensearch/rest/action/RestFieldCapabilitiesAction.java),
[FieldCapabilitiesRequest](https://github.com/opensearch-project/OpenSearch/blob/8f41a7a09efd4fc25dfb52f8fa392a1bb930c260/server/src/main/java/org/opensearch/action/fieldcaps/FieldCapabilitiesRequest.java),
and local requests against stock 3.9.0 on a temporary filesystem index.
Use the [reader handler](../crates/node/src/search_field_caps.rs) and
[HTTP tests](../crates/node/tests/it/field_caps.rs) to check both verbs.

| Item | Baseline gap | Acceptance and cost test |
| --- | --- | --- |
| 1. Field selection | Missing fields return a different exception. Empty selectors reach resolution. | Return stock 400 for missing, empty and comma-only lists. Deduplicate repeated names. Invalid selectors make zero storage calls. |
| 2. Index options | Invalid wildcard modes are ignored. Some flags are validated after alias resolution. | Use the same IndicesOptions rules as Count. Test invalid modes, conversion errors, blanks and bare flags before resolving anything. Keep index patterns refused. |
| 3. Constant filters | The handler does not interpret the request body. | Empty object and empty match_all preserve the result. Empty match_none yields empty indices and fields after normal target checks. Missing named indices still fail. No document search. |
| 4. Unsupported bodies | Ignoring a predicate could broaden the answer. | Reject unknown keys, malformed input, additional queries and nonconstant filters before lookup. Use the bounded recorder. Check all seven storage counters on warm calls. |

## Existing paths after the second sweep

| Item | Delivered | Remaining limit |
| --- | --- | --- |
| 5 | [Field caps](../crates/node/src/search_field_caps.rs) omit metadata_field on ordinary, mixed and unmapped leaves, following the 3.10 serializer. | No new synthetic capabilities or per-shard reads. |
| 6 | [Validate query](../crates/node/src/search_validate.rs) accepts false explain, rewrite and all_shards and rejects invalid flags before resolution. | True modes need real rewrite output or shard-wide validation. |
| 7 | [Explain](../crates/node/src/search_explain.rs) accepts _source=false and retains the document security refusal. | Even an empty stored_fields selection returns a get block with sequence metadata on stock. Returning projections needs a bounded, field-authorized fetch. |
| 8 | [Analyze](../crates/node/src/search_analyze.rs) explains lowercase on named indices, splits pattern with a fixed delimiter, and folds and sorts fingerprint terms with a 255 UTF-16 unit limit. | Only preview changes. Keep index-defined analyzers and pins ahead of built-ins. |
| 9 | [Term vectors](../crates/node/src/search_term_filter.rs) rank up to 25 terms per field with min/max term and document frequency on stored documents with fields and both statistics. | Keep artificial docs, analyzer overrides, larger queues and implicit dictionary lookups refused. |
| 10 | [Multi-search](../crates/node/src/search_msearch_options.rs) checks positive 32-bit URL hints before dispatch. Templates only take max_concurrent_searches of the three. | Headers keep existing client extensions and item-level handling. Stock rejects shard tuning in headers at envelope level. Prevalidating every header would require replaying the request. |
| 11 | [Field mapping](../crates/node/src/index_route/mapping_field.rs) includes eleven core metadata entries and stored routing configuration with one GET. | Plugin metadata and vector defaults require the corresponding engine and feature settings. |
| 12 | [Field caps filters](../crates/node/src/search_field_caps.rs) support one bool must, filter, should or must_not around an empty match_all or match_none. Pure negatives keep the index under stock rewrite. | Stock term on _index can match aliases even when the target is concrete. Name comparison alone can drop valid results. Avoid alias scans and shard searches. |

## All 51 unmatched shapes by prerequisite

Counts below group path templates, including alternative spellings. A
catalog scan bounded only by the number of indices still scales with index
count. Charge discovery only to explicit page requests. Cap raw work even when filters suppress every row. Leave named reads and idle costs unchanged.

| Priority | Family | Shapes | Delivery or prerequisite |
| --- | --- | ---: | --- |
| 13 | Root mapping, mapping/field and settings/name | 3 | Delivered through authorized descriptor pages. |
| 14 | CAT snapshots with and without repository | 2 | Delivered through published marker pages with page-local sorting. |
| 15 | Data stream stats, single and global | 2 | Reuse byte and max-timestamp rollups. Test rollover and deletion. No backing-shard fan-out. |
| 16 | Reindex, update-by-query and delete-by-query rethrottle | 3 | Deliver rate changes to the task owner. Verify effective rate, cancellation and unknown tasks. No polling. |
| 17 | Index block | 1 | Fence writers and drain in-flight writes before acknowledgment. Test owner replacement and retries. |
| 18 | Data stream modify | 1 | Atomic backing-index membership changes, write-index protection and rollback on conflict. |
| 19 | Index open and close | 2 | Persist a fenced lifecycle state respected by all roles across restarts. No idle index workers. |
| 20 | Index clone, split and shrink | 3 | Prove consistent target creation, shared storage accounting, routing correctness and failure cleanup. Automatic scaling alone does not implement these APIs. |
| 21 | Snapshot clone | 1 | Require repository-level reference safety, atomic publication and bounded copy costs. |
| Hold | CAT allocation and segment replication | 4 | Require meaningful physical placement and replication data. |
| Hold | Cluster allocation explain, reroute, awareness weights, decommission and voting exclusions | 8 | Require an actual placement or voting control plane with matching semantics. |
| Hold | Node and cluster hot-thread aliases, usage and secure-settings reload | 14 | Require genuine process diagnostics and secure administration. No synthetic node reports or background sampling. |
| Hold | Remote-store stats and restore, dangling index, workload stats and upgrade | 7 | Require matching storage, recovery and workload lifecycles. Avoid fabricated success. |

### Delivery decisions for items 13–21

The [catalog contract](specs/catalog-pages/SPEC.md) and [metered tests](specs/catalog-pages/VERIFIED.md)
cover the two complete walks. Use an unscoped administrator with `all_access`
when security is enabled. Every page checks access again.

1. Start with `GET /_mapping?size=8` or `GET /_cat/snapshots/backups?format=json&size=8`.
2. Consume the `indices` object or `snapshots` array. Repeat the same request
   with `&next_token=<returned token>` until `next_token` is null. Text CAT
   appends a continuation line. Keep the path and repository selector fixed.
3. Count raw keys, including stale or filtered entries. The default is 8 and
   the allowed range is 1–16. An empty page can still carry a token. Reduce
   size under memory pressure. No cursor state is stored. Concurrent edits
   can change the walk, so use a stable catalog for a repeatable export.

**13 · Root metadata.** [Index pages](../crates/node/src/index_route/catalog.rs)
serve GET on `/_mapping`, `/_mapping/field/{fields}`, their plural aliases,
`/_settings` and `/_settings/{name}`. Use the named read options for the same
projection. One LIST and at most size descriptor GETs per page in storage
order. Skip aliases and tombstones without expanding them. A complete export
still costs work proportional to catalog size.

**14 · CAT snapshots.** [Snapshot pages](../crates/node/src/snapshot_route/catalog.rs)
walk all repositories or one selected by path or query. Read one global LIST
or up to two scoped LISTs across legacy and current prefixes, one repository
lookup when scoped and at most two GETs per candidate. Check publication and
generation before emitting a row. No shard reads. Use `h` for columns and
`s` for page-local sorting. For global top N, retain the best N across all
pages using repository and ID to break ties. Duration is in milliseconds.
A missing failure reason stays null. No timeline or global sort is inferred
from marker order. The status decoder accepts up to 1,024 indices in a
snapshot record. A larger record fails the page even at `size=1`.

**15 · Data stream stats.** [Stream metadata](../crates/node/src/data_stream_route/render.rs)
supplies membership and the timestamp field through `GET /_data_stream/{name}`.
It lacks live bytes and the largest timestamp. First derive per-generation
summaries during existing commits, then sum bytes and reduce timestamps by
maximum over paged backing summaries. Require tests for rollover, failover
and deletion of the maximum. Stop until those summaries can stay exact
without shard scans or extra writes on the ingestion path.

**16 · Rethrottle.** [By-query execution](../crates/node/src/by_query/params.rs)
supports unlimited execution. Task cancellation remains available. Deliver
rate updates to the current owner, share one allowance across slices and
yield before admitting each batch. Test cancellation while waiting, owner
expiry, duplicate updates and measured throughput for all three jobs.
Sleeping in a progress callback would occupy a worker with resources held.
Stop until the scheduler can resume without polling or holding batch memory.

**17 · Index block.** Use `PUT /{index}/_settings` with
`{"index.blocks.write":true}` for a settings change. The [block settings](../crates/node/src/settings_route/block.rs)
do not drain admitted writes. Fence the owner epoch, reject new writes and
acknowledge only after older admissions finish. Verify retries and replacement
owners before exposing the stronger block acknowledgment.

**18 · Data stream modify.** [Stream changes](../crates/node/src/data_stream_route/mod.rs)
conditionally replace one stream record. Validate the entire action list,
protect write indices and publish membership and ownership together.
Test competing transfers, rollover and failure during publication. Stop at
single-record operations until a failed transfer leaves both streams intact.
Paging mutations would expose intermediate ownership.

**19 · Open and close.** Read and write blocks approximate access restrictions.
Persist a distinct closed state, fence owners and enforce it on readers after
restart without idle polling. Reopen must preserve independently set blocks.
Verify cached readers and concurrent manual block changes before using these
verbs. Clearing both settings could silently undo an administrator's policy.

**20 · Clone, split and shrink.** Use explicit `/_reindex` for a document copy
when its cost is acceptable. For resize, pin one consistent source generation,
validate target routing, share immutable segments, then publish the target.
Test source deletion, interrupted creation and routing in both directions.
Stop until accounting and cleanup protect shared files without copying the
entire index. Internal shard scaling provides no target publication guarantee.

**21 · Snapshot clone.** A fresh capture observes live data. A historical clone
must pin the selected source generation before [removal](../crates/meta/src/snapshot_remove.rs)
can release it. Publish target references atomically, release staging pins on
failure and verify restoration after concurrent source deletion and garbage
collection. Stop until those lifetimes can be guaranteed without copying data
or retaining abandoned pins.

## Reproduce the inventory

Run from the serverless root with the stock API directory as the argument.
The output lists each unmatched shape for route registration review.

```python
import json, pathlib, re, sys

api = pathlib.Path(sys.argv[1])
specs = [v for p in api.glob("*.json") if p.name != "_common.json"
         for v in json.loads(p.read_text()).values()]
entries = [p for v in specs for p in v["url"]["paths"]]
normalize = lambda s: re.sub(r"\{[^/{}]+\}", "{}", s)
stock = {normalize(p["path"]) for p in entries}
local = {normalize(s) for f in pathlib.Path("crates/node/src").rglob("*.rs")
         for s in re.findall(r'"(/[^"\s?#]*)"', f.read_text(encoding="utf-8"))}
missing = stock - local
print(len(specs), len(entries), sum(len(p["methods"]) for p in entries))
print(len({p["path"] for p in entries}), len(stock), len(stock & local), len(missing))
print(sum(any(normalize(p["path"]) in missing for p in v["url"]["paths"]) for v in specs))
print(sum(len(p["methods"]) for p in entries if normalize(p["path"]) in missing))
print(*sorted(missing), sep="\n")
```
