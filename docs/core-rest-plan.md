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

First update the pinned Lucene revision to `e67f220b2` and preserve the
existing unprefixed parent IDs. Keep that dependency change separate from
the REST fixes. Coordinate any future engine work with the lucene-rust
thread and wait for a published revision before updating serverless.

This delivery covers items 1–4 in one [field capabilities PR](specs/field-caps-requests/SPEC.md).
Stop after its review, regression tests, cost checks, full gate and merge.
The remaining rows are proposed subsequent batches, ordered by expected
client benefit and how locally the work can be done.

## Current batch — named field capabilities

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

## Next batches on existing paths

Each row begins with a stock comparison. Keep a refusal if a correct
answer would require unbounded work. Run positive, negative, permission
and request-budget tests before promoting any candidate to supported.

| Priority | Candidate and evidence | Delivery test and stop condition |
| --- | --- | --- |
| 5 | [Field capability output](../crates/node/src/search_field_caps.rs) emits metadata_field false on ordinary leaves. The 3.9 sample omitted it. | Compare 3.10 field metadata, aliases and mixed types. Check Dashboards fixtures before changing response keys. Use only opened mappings. |
| 6 | [Validate query](../crates/node/src/search_validate.rs) accepts only the q family and returns one validity bit. | Start with explicit false explain, rewrite and all_shards flags plus invalid values. Preserve the one-shard bound. Defer true modes until explanations and shard counts are accurate. |
| 7 | [Explain](../crates/node/src/search_explain.rs) lacks stored_fields and source selectors from the stock spec. | First test explicit source suppression and empty projections. For returned fields require field-level filtering, existing document access and a response breaker. Preserve the document-security refusal. |
| 8 | [Analyze](../crates/node/src/search_analyze.rs) refuses built-in lowercase normalizer explanations, pattern and fingerprint. | Capture stage names, Unicode offsets and token attributes. Start with lowercase on a named index. Require bounded regex work and unique-term memory before the other two. Zero global and warm storage calls. |
| 9 | [Term vectors](../crates/node/src/search_termvectors.rs) refuses filter and per_field_analyzer. | Compare min/max frequency and top-term tie ordering first. Limit candidates to existing vectors, keep per-item errors and avoid fetching source or a dictionary per term. |
| 10 | [Multi-search](../crates/node/src/search_msearch.rs) registers concurrency and prefilter hints. | Check malformed and zero values, template parity and item versus envelope errors. Never raise worker concurrency from an untrusted hint. |
| 11 | [Field mapping](../crates/node/src/index_route/mapping_field.rs) excludes synthetic metadata and vector defaults. | Compare configured metadata fields and engine-specific defaults with fixtures. Emit only values justified by the descriptor and feature switches. Keep one GET. |
| 12 | Broader index_filter queries on field capabilities | Only add cases that can prove a shard cannot match from already-held metadata. Check mixed aliases and stale summaries. Stop if it needs a document search or more shard opens. |

## All 51 unmatched shapes by prerequisite

Counts below group path templates, including alternative spellings. A
catalog scan bounded only by the number of indices still scales with index
count. Do not add periodic activity, implicit LISTs or one GET per discovered
index to close these gaps.

| Priority | Family | Shapes | Required evidence before implementation |
| --- | --- | ---: | --- |
| 13 | Root mapping, mapping/field and settings/name | 3 | Authorized, bounded metadata projection with shared reads. Test tenant isolation, overflow and constant request counts as the catalog grows. |
| 14 | CAT snapshots with and without repository | 2 | Read a bounded repository manifest. Prove sorting, timing, status and authorization without listing objects or getting each snapshot. |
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
