# Core REST sweep against OpenSearch 3.10

The [delivery plan](core-rest-plan.md) refreshes the inventory at
`f2015f197`, covers gaps inside existing routes and lists the prerequisites
for each deferred family. The original baseline follows.

The [stock API directory](https://github.com/opensearch-project/OpenSearch/tree/3.10/rest-api-spec/src/main/resources/rest-api-spec/api)
contained 168 endpoint specs and one shared parameter file. At `671ce328c`,
52 of 218 distinct stock path strings had no corresponding quoted literal
under `crates/node/src` after normalizing placeholder names. This is a
triage list. Help-only routes, generated paths and strings in tests can
skew the comparison. A matching literal does not establish method, role,
authorization, parameter or response parity.

## Changes checked separately

| API | Change | Cost boundary |
| --- | --- | --- |
| [Field mapping defaults](specs/field-mapping-defaults/SPEC.md) | Expand stored core field definitions, including multi-fields and inherited analyzers. | Same descriptor GET. Reserve expansion for each emitted definition. |
| [Analyze](specs/analyze-builtins/SPEC.md) | Preview simple, whitespace, stop and classic with Lucene token streams. | Global and warm requests add no storage operations. Reuse the open shard for field lookup and charge analyzer scratch to the request. |
| [Named index metadata](specs/index-metadata-selectors/SPEC.md) | Match star patterns across mapped leaf paths and setting names. Validate boolean flags before lookup. | One descriptor GET for one concrete index. Charge expanded field paths to the request breaker. |
| [Grok discovery](specs/grok-discovery/SPEC.md) | Serve built-in patterns, optionally sorted, under the stock cluster permission. | Fixed local bank. No storage operations. |
| [Explain and term vectors](specs/core-document-reads/SPEC.md) | Enforce required routing, including per-item errors. Resolve single-index path aliases for term vectors. Validate URL booleans and support both statistics spellings. | Reuse descriptor parsing, alias resolution and the mapping on the opened shard. No extra lookup per document. |

## Remaining candidates

| Stock path families | What to establish before serving them |
| --- | --- |
| `/_mapping`, `/_mapping/field/{fields}`, `/_settings/{name}` | Global discovery needs a bounded, authorized catalog walk and a limit on descriptor reads. Named-index forms already exist. |
| `/_data_stream/{name}/_stats`, `/_data_stream/_stats` | Prefer existing rollups for bytes and maximum timestamp. Opening every backing shard to answer a stats call scales with retention. |
| `/{index}/_block/{block}` | Verify enforcement on in-flight writes and every writer before acknowledging the block. A settings update alone cannot guarantee that. |
| `/_data_stream/_modify`, index open, close, clone, split and shrink | Require consistent metadata transitions and fencing. Stock split and shrink create targets with semantics distinct from automatic shard changes. |
| Reindex, update and delete by query `_rethrottle` | Route to the owning task and apply the rate to running work. A successful acknowledgement needs an effective throttle. |
| CAT snapshots and snapshot clone | Check repository support, authorization and bounds on listing and copying. |

## Deployment-specific operations

Physical allocation, segment replication, voting, decommissioning,
awareness weights, node hot threads, usage, secure-settings reload,
dangling indices, workload statistics, remote-store recovery and index
upgrade require deployment-specific semantics. See the
[administration matrix](compatibility.md#core-administration-differences).
The sweep adds no synthetic node state, placement controls or polling.
