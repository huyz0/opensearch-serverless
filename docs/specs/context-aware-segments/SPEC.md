# Context-aware segments (segment partitioning)

## Serves

Compat goal (stock plugins and clients talk to the server): OpenSearch's `index.context_aware.enabled` and the `context_aware_grouping` mapping field, which keep each segment to one partition (the "bucket") so merges never mix partitions and a partition drops or searches cheaply. lucene-rust already writes and merges such segments (`SegmentPartitioning::opensearch()`, `lucene-index/src/index_writer/segment_partitions.rs`); serverless does not open its writer with it, and the mapping parser refuses `context_aware_grouping` (`crates/doc/src/mapping/object.rs`). Principles: [settings](../../principles.md#settings), [switches](../../principles.md#switches-and-defaults).

## Change

1. **Index setting `index.context_aware.enabled`** (bool, `Scope::Index`, default `false`, **final**: set at index creation, refused on update, as stock). A registered persisted setting, never an env var. No cluster default and no `OSS_*` knob.
2. **Mapping**: `context_aware_grouping` accepted on the root object with `fields` (exactly one name, which must be a mapped property; stock refuses several) and optional `script` (painless only). A mapping that names it on an index with the setting off is refused as stock does. A `script` (`source`, `lang` painless) names the partition from `ctx`, a map of the field name to its value (numbers stay numbers); it is compiled when the mapping is accepted, may not change on a mapping update, and is evaluated by the writer on each write and again on replay, so it must be a pure function of its value. No WAL change.
3. **Writer**: a shard of an enabled index opens its writer with `SegmentPartitioning::opensearch()` and adds each document under its partition: the grouping field's value (as text), else the default partition `-2` for documents the grouping field does not give (no-ops, delete tombstones, documents missing the field), as stock.
4. **Segments** carry the `bucket` `.si` attribute and the `.fnm` attributes on `_id` and `_seq_no`, so the Java shell and stock OpenSearch read and merge them (shared blob format).
5. **Not changed**: the read path (a reader needs no knowledge of the attribute), the blob layout, the write log (one per node), the publish protocol, and indexes with the setting off (byte-identical segments, same requests).

### Open design point: how the shard buffers per partition

`Shard` writes through a single-buffer `IndexWriter`; the per-partition buffers exist only in lucene-rust's `ConcurrentIndexWriter`. Options:

- **A.** Move the shard of an enabled index onto `ConcurrentIndexWriter` (partitioned). Reuses lucene-rust unchanged; a different writer type behind one index setting.
- **B.** Add a partition argument and per-partition buffers to the plain `IndexWriter` in lucene-rust (flush each partition's buffer into its own segment). Serverless keeps one writer type; lucene-rust grows.
- **C.** One `IndexWriter` per partition inside the shard (stock's `CompositeIndexWriter` shape). Most code, most memory, a writer per partition.

Decided below.

### Decision (three independent reviews, 2026-12-08)

**B, as per-partition buffers inside the plain `IndexWriter`, flushed together at refresh.** Reviewers briefed with the options, not a conclusion: one picked A, two picked B (the second after the A-versus-flush-on-change dispute was put to it). Reasons for B: the shard is written against `&mut IndexWriter` (replay, tombstones, `_trusted` adds, commit, merge admission, native flush), and `ConcurrentIndexWriter` takes `&self`, lacks those methods and accepts only the explicit-document path, so A needs a second code path through takeover and replay; C pays a writer per partition. B keeps replay unchanged (the partition is a pure function of the document, passed per add; nothing is persisted) and leaves a setting-off index on today's single buffer. A naive flush-when-the-partition-changes rule is rejected: interleaved bulks (A,B,A,B) would flush one tiny segment per change. Risks the reviewers named, now in the criteria: the flush's native scratch reservation and `BUFFER_BYTES` are sized for one buffer (AC-9); an update that changes a document's grouping value leaves the old version in another partition's segment, so the soft-update by `_id` must reach across partitions (AC-11). Work: a lucene-rust PR first (partition argument and a map of buffers on `IndexWriter`, re-pinned here), then the shard.

## Bound

Partitions multiply segments: a refresh with `P` live partitions flushes up to `P` segments, not 1. The shard bounds this: `index.context_aware.max_partitions` (int, `Scope::Index`, dynamic, default 128; stock bounds its lookup map similarly). A document of a new partition past the bound is refused with a typed 429-class error naming the setting, never silently merged into another partition. Idle partitions cost nothing (no buffer, no request).

## Acceptance criteria

- AC-1: `index.context_aware.enabled` is registered as an index-scope bool, default false, and `the_nodes_settings_form_a_valid_registry` passes; creating an index with it `true` stores it, and updating it on an existing index is refused with stock's message.
- AC-2: with the setting on, documents of three partitions written in an interleaved order flush to segments that each record one partition in the `bucket` `.si` attribute, and `_id` and `_seq_no` record it in `.fnm`; read back through the Java-compatible segment reader.
- AC-3: with the setting on, a merge of segments from two partitions is never formed (asserted on a forced merge and on the natural policy); segments of one partition merge as before.
- AC-4: a document missing the grouping field, a no-op and a delete tombstone land in the default partition `-2`.
- AC-5: `context_aware_grouping` with `fields` of one mapped property is accepted; zero fields, two fields, an unmapped field, or a non-painless `script` are refused with stock's messages; the mapping is refused on an index with the setting off.
- AC-6: with the setting off, segments are byte-identical to today's for the same documents and the existing writer tests pass unchanged (`index.context_aware.enabled=false` is the pinned old behaviour).
- AC-7: a new partition past `index.context_aware.max_partitions` is refused with the typed error and the documents already buffered are untouched; raising the bound lets the same document in.
- AC-8: S3 requests, counted by the meter on a 3-partition, 1,000-document bulk then refresh: PUTs equal `partitions flushed` segment blobs plus the unchanged log and head PUTs, 0 LIST, GET count and sequential depth equal to the setting-off index; the measured numbers are in VERIFIED.md and `provisional` (emulator).
- AC-9: CPU and memory: indexing the same 100k documents into 1 partition and into 3 partitions with the setting on is within 5% of the setting-off throughput, and the indexing-buffer reservation per partition is within the shard's existing indexing-memory bound (the pool refuses before allocating, never past it). Numbers `provisional`.
- AC-11: an update that moves a document from partition `a` to `b` leaves one live version (in `b`) and the `_id` soft-delete reaches the old segment in `a`; a delete tombstone lands in `-2` and hides the document wherever it lives.
- AC-13: with a `script`, the partition is the script's result; a script that throws, returns a non-string or names over 256 bytes refuses the live write as 400 `script_exception` and indexes nothing; replay re-evaluates the script and a failure there takes the default partition; a script that does not compile, or a change to it on a mapping update, is refused.
- AC-12: an interleaved A,B,A,B,A,B write followed by a refresh gives exactly 2 segments, not 6, and alternating small bulks give at most one segment per partition per refresh.
- AC-10: a shard reopened from its published segments (takeover) keeps merging per partition: the partition is read from the segments' `.si`, not from memory.

## Test plan

AC-2 and AC-3: lucene-rust's own `partition_tests.rs` already cover the writer; the serverless tests drive `Shard` with the setting on and read the segment attributes through `lucene-index`, red first on today's code (the attribute is absent). AC-4: a shard test per document kind. AC-5: mapping parser table test, red because the key is refused today. AC-7: a shard test with `max_partitions=2`. AC-8 and AC-9: the request-budget rig (`docs/specs/request-budgets`, a row for the partitioned bulk) and `crates/writer/benches/shard_index.rs`, run before and after.

## S3 request budget

Per bulk or refresh on an enabled index: segment PUTs scale with the **partitions touched in that refresh** (a node-count and byte-bounded quantity: the bound above caps it), not with records, documents or indexes; log PUTs, head compare-and-swap and node-log writes are unchanged; 0 LIST; round-trip depth unchanged (a flush's segments are written in one round). An idle partition or index makes no request. Setting-off indexes: unchanged. If the measurement in AC-8 shows the segment PUTs exceed one per partition per refresh, the slice does not ship.

## Switch

`index.context_aware.enabled`, default `false`, final. It is a stock feature (experimental there behind a feature flag), changes segment count by design, and has a measured downside (more, smaller segments), so it stays off by default and is never flipped by a measurement; there is no cluster default. Both values run in CI.

## Slices

1. Setting, mapping `fields` form, writer opening with partitioning and per-document partition (design point decided), `max_partitions` bound, AC-1 to AC-8, AC-10.
3. Search or stats surfaces if stock exposes any (checked against the Java before this slice is specified).

## Risks

- More segments per refresh raise PUTs and small-segment merge load: bounded by `max_partitions`, measured in AC-8.
- A high-cardinality grouping field (a tenant id) hits the bound quickly; the refusal is loud by design.
- Stock treats the feature as experimental; the segment attribute names may change upstream. The format constants live in lucene-rust and are pinned by its differential tests.
- Option A or C may lengthen the write path for enabled indexes; AC-9 would show it.
