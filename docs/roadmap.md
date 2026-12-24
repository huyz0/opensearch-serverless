# Roadmap

Built as a strangler beside the Java serverless shell, sharing its blob formats, one role at a time, by porting the Java ([porting.md](porting.md)) and proving OpenSearch compatibility as it goes ([compatibility.md](compatibility.md)). Each stage ends with a gate; a stage that fails its gate stops there and the Java role keeps serving. Basis: the assessment "lucene-rust, hsearch and pstore: what the serverless shell should do with them" (2026-11-14), section 3.

## 0. Foundation (this repository's first commit)

- Workspace, crate layout, gates, hooks, CI on plain Linux runners, agent instructions and skills.
- `oss-blob`: S3 request kinds, price classes, the meter.
- Decided: lucene-rust is the only sibling project used as code, as pinned git crates (other crates are the writing thread's choice); hsearch and pstore are references ([ADR 0002](adr/0002-runtime-dependencies.md)). Licence Apache-2.0 ([ADR 0003](adr/0003-apache-2-licence.md)).

## 1. Test harness and blob store (done 2026-11-15)

- **Memory foundation** ([ADR 0004](adr/0004-bounded-memory-and-streaming.md)): a node memory budget with named pools and reservations, a fixed-size buffer pool, and a test harness with a counting allocator that reports peak memory.

- An **in-process S3 emulator** with injectable latency, failures and request counting, streaming bodies through pooled buffers, so every test runs without Docker. RustFS as a plain binary stays optional for wire-level runs.
- The store trait in `oss-blob` and an S3 implementation, every call metered, reads and writes streamed in bounded chunks from the buffer pool (no whole-blob `Vec<u8>`), tested against the emulator and RustFS, with a peak-memory assertion.
- Request-count and round-trip-depth assertions as tests from the start (an idea from pstore).
- The store ports the shell's `MeteredBlobStore` and its blob-container use.
- The compatibility harness: fixture format, normaliser and runner, ready for the first endpoint.

Delivered: the memory budget, reservations and buffer pool (`oss-mem`); the counting allocator (`oss-testkit`); the blocking, metered, streaming store trait and in-process emulator (`oss-blob`, [ADR 0005](adr/0005-io-model.md), Proposed); `PooledStore`, which streams bodies through the node buffer pool and answers `Busy` when it is empty, with a test showing a 16 MiB object moves through one 64 KiB buffer (no extra heap on GET); and the compatibility harness with its first recorded fixtures (`oss-compat`).

Carried into stage 2: the real S3 client over SigV4 (ADR 0005), tested against the emulator and an optional RustFS binary; the bounded I/O pool, shared with lucene-rust's fetch executor.

## 2. Reader node

- Read the Java shell's published commits and segment blobs (one blob per segment, node packs) through lucene-rust's `CachedBlobDirectory` and page cache.
- Accept pushed tail records and search them through lucene-rust's realtime search.
- Answer `_search` for a declared DSL subset, porting OpenSearch's DSL parsing and query phase for it; the Java coordinator routes supported requests here and the rest to Java readers.
- A streaming REST body path for search requests and responses; tail records pushed over bounded channels.
- **Gate:** the compatibility suite passes for the subset (golden fixtures from OpenSearch), and the same answers as a Java reader on the shell's REST suites; idle index makes zero periodic requests (a test); heap per held shard measured.

## 3. Writer node

- Node write log with conditional-create fencing, segment build, one-blob-per-segment upload, commit publish and push, takeover.
- Runs in a mixed fleet with Java writers, writing the same formats.
- **Gate:** the shell's crash, takeover and fencing suites pass against the Rust writer; write p99 within 5%; no extra S3 requests.

## 4. Coordinator and REST

- REST, routing, fan-out and reduce, ported from OpenSearch and the shell. Java remains only for features not yet ported, then retires.
- **Gate:** the compatibility suite and OpenSearch's REST YAML suites for every in-scope endpoint, with skips listed.

### Stage 4, parity plan R7: status

Done and on main: routing, fan-out and reduce, document APIs, index admin, cluster and health REST, node assembly and roles, the one-node usable-index replay ([node-usable-cluster](specs/node-usable-cluster/SPEC.md)), forwarded reads ([node-read-forward](specs/node-read-forward/SPEC.md)), and the three-node REST suite ([node-cluster-suite](specs/node-cluster-suite/SPEC.md)). A top-level `top_hits` is merged and rendered in the search path ([coordinator-search-top-hits](specs/coordinator-search-top-hits/SPEC.md)).

R7 is complete: every item of the plan's R7 table is on main. Carried beyond it:

- `top_hits` inside a bucket aggregation: no reader serves it yet ([top-hits-agg](specs/top-hits-agg/SPEC.md)), so the reduce waits for that (R10).
- Fixtures: the bucket aggregations' expected bodies are read from the Java and not yet recorded against a stock node (see compatibility.md).
- The suite's RustFS run ([node-cluster-suite](specs/node-cluster-suite/SPEC.md) AC-5) has not been made with a binary.

## Parity plan R3 to R15: status (2026-11-27)

Counted by task from the plan "Rust serverless OpenSearch: plan to Java parity" (76 tasks), against `docs/specs/*/VERIFIED.md` and [compatibility](compatibility.md). **Done**: merged, with its acceptance evidence. **Built**: merged, but a named piece or proof is missing, or it is unwired or off by default pending evidence. **Left**: not built. Emulator and RustFS numbers are provisional.

| Milestone | Tasks | Done | Built | Left | Open |
|---|---|---|---|---|---|
| R3 storage and metadata | 7 | 7 | 0 | 0 | |
| R4 membership, placement, routing | 4 | 4 | 0 | 0 | |
| R5 node write log, fencing | 5 | 5 | 0 | 0 | |
| R6 indexing, mappings, publish | 6 | 6 | 0 | 0 | |
| R7 coordinator, usable cluster | 7 | 7 | 0 | 0 | |
| R8 takeover, janitor, reconcile | 7 | 7 | 0 | 0 | R8.6 done: the frozen-node suite freezes a real node process with SIGSTOP and asserts the held head ([frozen-node-suite](specs/frozen-node-suite/SPEC.md)); a RustFS leg of that suite is NOT-RUN (RustFS ran only for takeover scale and the cluster suite) |
| R9 freshness | 4 | 4 | 0 | 0 | |
| R10 search breadth, prefetch | 8 | 8 | 0 | 0 | R10.1 and R10.2 done 2026-11-28, with the accepted gaps below: the `nested` query is served, and a node maps and writes nested objects (ADR 0067; `serverless.nested.enabled` is on by default since the release-build soaks of 10,000 and 40,000 documents held the write p99 and request counts, provisional, [nested-fields](specs/nested-fields/VERIFIED.md); crash tests of a nested index not run); R10.2: a size 0 aggregation carries stock's `terminated_early` where stock counts the query from the index ([size-zero-terminated-early](specs/size-zero-terminated-early/SPEC.md)); avg, min, max and value_count under `nested`, the pool refusing a nested search and a 10,000-document read-side soak are tested (provisional); stock-OpenSearch 3.10.0 answers replay for 32 query and 22 aggregation steps and the 13 recorded gap steps (stock-breadth-compare AC-4); the write side of the nested soak is run ([nested-fields](specs/nested-fields/VERIFIED.md)); R10.1 has an evidence line for each of AC-1 to AC-11, and the node tests written after the code were seen red under a planted mutation, except that the log-only claim of `a_nested_document_in_the_log_is_searched_beside_a_published_one` is not proven (nested-fields VERIFIED.md); not run: `terms` ordered by a nested sub-aggregation, a recorded stock answer for `min` under `nested`; the `nested`, `reverse_nested`, `missing`, `date_range`, `global`, `significant_terms` and (ordered by a sub-aggregation) `histogram` and `date_histogram` aggregations are served |
| R11 packs, log commits, buckets, schemas | 5 | 1 | 2 | 2 | R11.4 done: mappings are shared in memory by content and schema blobs are deliberately not stored ([ADR 0054](adr/0054-parsed-mappings-are-shared-by-content.md)); R11.1 packs are wired into the node behind `serverless.segments.node_pack.enabled`, off, with no collector ([node-pack-wiring](specs/node-pack-wiring/SPEC.md)); R11.3 buckets are off by default; R11.2 log commits on by default since the cost soak (staging, logged commits, opening from them: [ADR 0064](adr/0064-commits-are-staged-and-checkpointed.md)); R11.5 cost soak measured over node packs and the three commit defaults flipped on ([commit-cost-soak](specs/commit-cost-soak/SPEC.md)); 1,000 shards publishing into packs make 1.02 requests a publish against the blob mode's 2.0, no LIST ([pack-cost-soak](specs/pack-cost-soak/SPEC.md)), a dead node's 844 packed shards are taken in 1.001 times the blob time with 1% fewer requests ([pack-takeover-scale](specs/pack-takeover-scale/SPEC.md)), first search of a packed node at 1,000 shards opens in 1.001 times the blob time with equal requests ([pack-first-search](specs/pack-first-search/SPEC.md)) |
| R12 warm scale-out, roles, zones | 5 | 3 | 2 | 0 | R12.1 and R12.2: warm copy is off by default, AC-3 to AC-9 checks that run on the emulator now pass; a 1,000-shard peer, a Java joiner and RustFS now measured (reader-warm-copy VERIFIED.md); NOT-RUN: RustFS's own CPU and bytes served, and the decision on the default (the owner's) |
| R13 big writes, admission, guardrails | 5 | 5 | 0 | 0 | |
| R14 snapshots and the rest of the API | 8 | 7 | 1 | 0 | R14.6 built, not done: Painless scripts run in the node behind `serverless.scripting.painless.native_compile`, on by default since 2026-12-02 ([painless-default-on](specs/painless-default-on/VERIFIED.md): 1.3x an expression script at p50 on a debug build, memory, statement and per-search limits in force; [painless-front-end](specs/painless-front-end/SPEC.md), whose VERIFIED.md records AC-1 to AC-3, AC-6 and AC-7 and has AC-4 partly (allocation bound and IR cap, [painless-limits](specs/painless-limits/VERIFIED.md), lucene-rust#616; call depth 128 and list growth not) and AC-5 unmet; the engine's compile is cached process-wide and growth is charged, lucene-rust#675 and #676). Each site has its own evidence: `script_score` ([painless-script-score](specs/painless-script-score/VERIFIED.md)), `script_fields`, `_script` sort and `function_score` (expression and Painless), the ingest `script` processor, `_update`, bulk update, `_update_by_query`, `_reindex`, `scripted_metric`, script and `moving_fn` pipeline aggregations, stored script ids ([stored-script-ids](specs/stored-script-ids/VERIFIED.md)), search pipelines and their default; NOT-RUN: AC-5 of the front end and the rest of AC-4, a release-build cost run and a stock-OpenSearch comparison of the script sites; R14.8 stock restore and export done; R14.8 stock restore and export done; restore in the background (off by default) done (the export's 403 on registering as a non-admin and a RustFS leg are NOT-RUN) |
| R15 k-NN, security, extensions, soak | 5 | 5 | 0 | 0 | R15.3 done for the analyzer point, its gaps accepted by the owner (2026-11-27): the pinned-module search time against the built-in analyzer, hostile modules racing one gate with other tenants, a soak of minutes, a Java node run on RustFS, the 60 s replay reservation wait, a bulk-request hostile soak, call counts of multi-term and multi-clause queries, and the other items marked NOT-RUN in [extension-analyzer](specs/extension-analyzer/VERIFIED.md); R15.4 done on one live run against the released Job Scheduler and ISM 3.9.0.0 on the Java shell and a 1 GiB streaming memory test ([plugin-proxy](specs/plugin-proxy/VERIFIED.md)); alerting runs live (CRUD and search; painless trigger scripts not run); anomaly detection runs live (detector CRUD and search on a Rust-owned source index with metric and bucket aggregations on a long field; a double field is refused because the reader has no double type); ML Commons runs live (model group CRUD, search and stats; no model registered or run); learning to rank is ported natively, not proxied, by the owner's decision ([ltr](specs/ltr/SPEC.md), [ADR 0071](adr/0071-learning-to-rank-is-ported-natively.md)): evaluators, the feature store routes, the `sltr` rescore with a model cache, `ltr_log`, `_stats` and `_clearcache` are built, off by default until [#867](https://github.com/huyz0/opensearch-serverless/pull/867) (the default-on flip, awaiting the owner); R15.5 done, its gaps accepted by the owner (2026-11-27): a virtual-clock soak runs 7 days of take-overs, thaws, dead-log collection, orphan sightings, point-in-time expiry and idle-index requests in seconds, and a 60 s real-time smoke run holds real timers and scheduling ([virtual-time-soak](specs/virtual-time-soak/SPEC.md)); it does not cover memory, descriptor and thread drift over days, real latency and `Instant::now` timeouts, a real store, a mixed fleet, clock skew between nodes and the pack collector; Prometheus metrics served at `/_prometheus/metrics` for S3 requests, memory pools and the search gate and queue ([prometheus-metrics](specs/prometheus-metrics/SPEC.md)) |
| **Total** | **76** | **67** | **7** | **2** | |

67 of 76 tasks are done (88.2%); 74 of 76 are done or built (97.4%). The 7 built tasks wait on soaks, live Java plugins, stock-OpenSearch comparisons, a 1,000-shard peer, and default flips, not on code.

## Stock-cluster mode

A Rust node joins an existing stock OpenSearch cluster with no change to the Java nodes, then hosts `hybrid` and `ebs` indices in it, and an index switches from stock to serverless without a client seeing it ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)). Serverless mode stays the default and unchanged. Phases, each with its checkable criterion in the ADR:

0. Composition spine: `NodeProfile`, `IndexEngine`, EBS moved onto it, the `check-mode-branches` tree check; behaviour-neutral for serverless.
1. Stock member: cluster state on the Java wire, Zen2 follower, coordinating-only node.
2. Shard-level wire, both directions.
3. Stock engine: local Lucene shards, translog, document replication, peer recovery with Java nodes.
4. Serverless and EBS indices in a stock cluster.
5. Switching an index from stock to serverless, in place.
6. A Rust cluster manager, then all-Rust stock clusters.

They ship as milestones a user can try, serverless indices before the stock engine (ADR 0218, "Milestones, ordered for value"):

- **M1. Join** (phase 1): a Rust node holding no data joins a running stock 3.10 cluster.
- **M2. Serverless indices in a stock cluster** (phases 2 and 4): `hybrid` and `ebs` indices live on Rust nodes, stock indices on Java nodes, with a first performance comparison against a stock index.
- **M3. Move an index to serverless**: reindex or restore a stock snapshot as `hybrid` or `ebs`, then flip the alias.
- **M4. Rust data node for stock indices** (core search code moved out of `oss-reader`, then phase 3, then phase 5's in-place switch), accepted only when it matches or beats a Java data node on indexing throughput and search p99 on the same machine.
- **M5. Rust cluster manager** (phase 6).

## Alongside

- **Extensions:** C and WASM modules, with an ABI designed here and informed by hsearch's ABI v1, added when the reader needs its first one.
- **Cost guardrails:** per-request blob cost and freshness in responses, per-index request counters (an idea from pstore).
- **Cross-reference:** lessons found here go back to hsearch and pstore as notes or issues.
