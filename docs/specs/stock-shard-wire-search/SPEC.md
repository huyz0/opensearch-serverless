# Stock shard wire: search phases

## Serves

Phase 2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node in a stock cluster takes the search shard phases a Java coordinator sends to the shards it hosts, and answers them in the bytes the coordinator reads. Bulk and get are in [stock-shard-wire](../stock-shard-wire/SPEC.md); the aggregation results are in `docs/specs/stock-shard-wire-aggs/`.

## Change

`crates/stock-wire/src/search/` gains codecs at wire 3.10.0 (`WireVersion::SHELL`) for these `SearchTransportService` actions, each request and its answer:

| Action | Request | Answer |
|---|---|---|
| `indices:data/read/search[phase/query]` | `ShardSearchRequest` | `QuerySearchResult`, or `QueryFetchSearchResult` when the search reaches one shard |
| `indices:data/read/search[phase/fetch/id]` | `ShardFetchSearchRequest` | `FetchSearchResult` |
| `indices:data/read/search[phase/fetch/id/scroll]` | `ShardFetchRequest` | `FetchSearchResult` |
| `indices:data/read/search[can_match]` | `ShardSearchRequest` | `CanMatchResponse` |
| `indices:data/read/search[free_context]` | `SearchFreeContextRequest` | `SearchFreeContextResponse` |
| `indices:data/read/search[free_context/scroll]` | `ScrollFreeContextRequest` | `SearchFreeContextResponse` |

with what they carry: `ShardSearchContextId`, `OriginalIndices` and `IndicesOptions`, `AliasFilter`, `Scroll`, `SearchSortValuesAndFormats`, `RescoreDocIds`, `TopDocsAndMaxScore` (scores, sorted, collapsed), `SortField`, sort values, `TotalHits`, `SearchHits` and `SearchHit` (nested identity, explanation, document and meta fields, highlight fields, sort values, matched queries with scores, shard target, inner hits), and `MinAndMax`. The aggregation codecs import hits, top docs and sort values from here.

`SearchSourceBuilder` and an alias's filter query carry no length on the wire, so each is read field by field to find its end. They are read with `oss_transport::actions::search_shard`'s readers, which already read both at 3.10.0 for the part a Rust node runs (two public entry points added there: `Source::read` and `read_query`), and kept as the bytes read beside the parsed view. A source field or query a Rust node does not run is refused by name, as that reader refuses it. A query result's aggregations are length-prefixed (`DelayableWriteable`), so they are carried as bytes for the aggregation codecs to read.

Not changed: no wiring into `oss-node`, no handler, no action registered on any node. A serverless `oss-node` build does not compile this crate, and no request count changes.

## Acceptance criteria

- AC-1: every row of `crates/stock-wire/tests/fixtures/search.txt` (22 rows written by `fixtures/stock-wire/SearchWireRecordings.java` with the 3.10.0 classes, each read back and rewritten by Java to the same bytes before it is recorded) decodes, consumes every byte, and re-encodes to the same bytes, except the two rows a Rust node refuses (AC-3). The rows cover: a query request with a bool/term/range source, `_source` filtering, a total-hits bound and a timeout; a query request with every optional field set (scroll, alias filter, index boost, request cache, network times, cluster alias, routings, preference, bottom sort values, reader id, keep-alive); a can-match request; fetch requests with a score doc, a field doc of five sort value kinds, and none; both free-context requests; both free-context answers; can-match answers with and without a min and max; query results by score, sorted (formats, rescore doc ids, timed out, terminated early), collapsed, with aggregations, and null; fetch results with every hit part and inner hits, and empty without a total; a query-and-fetch result.
- AC-2: values built in Rust, not decoded, encode to the recorded bytes of one row of each message type: a `ShardSearchRequest` (`can_match_request`, its source built by `SearchSource::new`), a `ShardFetchSearchRequest`, a `ShardFetchRequest`, both free-context requests, `SearchFreeContextResponse`, both `CanMatchResponse` rows, a sorted `QuerySearchResult` and the null one. Bytes equal to Java's are bytes Java's constructor reads, since the recorder checked Java reads each row back to the same bytes.
- AC-3: what is not ported is refused with `Error::Unsupported` naming it, never mis-decoded: a source with a sort (`a search source part [sort]`), a `match` query (`a query [match]`), a suggest or profile result in a query result, a profile result in a fetch result, aggregated DFS statistics in a fetch request, and an unknown sort value type, top docs kind, sort field type, missing value id, total hits relation, search type, last-emitted-doc flag, explanation value type and indices option ordinal, each by its number.
- AC-4: every proper prefix of every row is an error, and every single-byte change (all 255 values) of the first 64 bytes of each row decodes to a value or an error, never a panic. A count larger than the bytes left is refused before anything is allocated for it, and no reader reserves more than 16 items ahead of what it has decoded, so a 1 MiB message of hits or explanations nested 32 deep, each level declaring as many items as the bytes left allow, holds under 4 MiB at its peak. Inner hits (one level a hit), nested identities and explanations each nested past 32 levels are refused.
- AC-5: `scripts/tree-checks.sh` (port map, layering, crate layout, module size) passes, every source file under 500 lines; clippy with the workspace lints is clean for `oss-stock-wire` and `oss-transport`.

## Test plan

- AC-1, AC-4: `crates/stock-wire/tests/search/main.rs`, `every_recording_decodes_and_re_encodes_to_the_same_bytes` and `no_prefix_or_byte_change_panics`; `nesting_and_counts_past_the_bytes_are_refused` in `tests/search/fields.rs`; `nested_readers_hold_memory_in_proportion_to_the_input` in `tests/search_alloc.rs`, its own binary for the process-wide counting allocator.
- AC-2: in `tests/search/built.rs`, `a_can_match_request_built_here_is_the_recorded_bytes`, `fetch_requests_built_here_are_the_recorded_bytes`, `small_messages_built_here_are_the_recorded_bytes`, `a_sorted_query_result_built_here_is_the_recorded_bytes`, `fetch_results_built_here_are_the_recorded_bytes`; field checks of the other rows in `tests/search/fields.rs`: `the_full_request_keeps_every_field`, `the_basic_request_reads_its_source`, `query_results_by_score_collapse_and_aggregations` and `fetch_results_keep_every_hit_part`.
- AC-3: the two refused rows in the round-trip test; `a_suggest_a_profile_or_dfs_statistics_are_refused_by_name`; unit tests in `search/sort.rs`, `search/request.rs`, `search/phase.rs`, `search/hit_parts.rs`, `search/context.rs`, `search/wire.rs` and `search/source.rs`.
- AC-5: the tree checks and clippy.

## Recording

The recorder compiles and runs against the `org.opensearch` 3.10.0 jars from Maven Central (`opensearch`, `-common`, `-core`, `-x-content`, `-geo`, `-telemetry`, `-task-commons`, `-secure-sm`, `-cli`, `-concurrent-queue`, `-arrow-spi`) with Lucene 10.6.0 and the dependencies the 3.10.0 POM names; `opensearch-3.10.0.jar` had SHA-256 `ca1db4ed10eb9af50413c7e61e148ec13a9c32f6ba9a13f4096211f0c133e4bb`. The command is in the recorder's header. A byte change needs a new recording, never an edited row.

## S3 request budget

Unchanged. The crate makes no store request and is not compiled into a serverless node.

## Switch

None: nothing calls the codecs yet. `oss-node` will depend on the crate only under its `stock` feature, off by default (ADR 0218, section 6).

## Risks

- **Phases not ported.** A request with a scroll, a point in time (reader id) or a DFS search type decodes, but the phases that continue it (`[phase/query/scroll]`, `[create_context]`, `[free_context/pit]`, `[phase/dfs]`, `[phase/query/id]`) are not ported; `ShardSearchRequest::unported_phase` names the first, so a handler refuses rather than open a context nothing continues.
- **This node's bounds.** The source reader refuses a window (`from` plus `size`) past 10,000, nesting past 16 and more than 1,024 queries, as `a search past this node's bound`. Stock's window comes from `index.max_result_window`, so a request stock serves can be refused here.
- **Generic values.** `generic.rs` (shared, owned by the bulk and get slice) still reserves a declared count before decoding nested values; hits reach it through document fields and sort field missing values. Its own follow-up applies the same cap.
- **A narrow source.** The search source reader runs only what a Rust node runs today (no sort, highlight, stored or docvalue fields, search_after, collapse, rescore, suggest, script fields, post_filter, and the query types `oss_transport` reads). A stock coordinator sending any of them gets a refusal by name. Widening the source reader is the next search slice; the envelope around it does not change.
- **Map order.** Stock reads hit fields, highlight fields and inner hits into hash maps and matched queries into a sorted map, so a Java node relaying a hit may change their order. The codec keeps the order on the wire; a coordinator does not depend on it.
- **Recording drift.** The rows come from the 3.10.0 jars, not off a live node. Slice G's rig will replay them against a live node.
