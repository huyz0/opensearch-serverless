# 0199: Context-aware segments flush per partition in the plain writer

Status: accepted (three independent design reviews, 2026-12-08; two chose per-partition buffering in the plain writer). The first slice flushed at every change of partition, which made segment PUTs scale with partition changes; two independent diff reviews refused that. The plain writer in lucene-rust now keeps one buffer per partition (huyz0/lucene-rust#708), so a refresh writes one segment per partition.

## Context

Stock OpenSearch's `index.context_aware.enabled` keeps each segment to one partition, the value of the mapping's `context_aware_grouping` field, and records it in the segment's `bucket` attribute so merges never mix partitions ([spec](../specs/context-aware-segments/SPEC.md)). lucene-rust writes and merges such segments, but routes documents to per-partition buffers only inside `ConcurrentIndexWriter`. The shard writes through the plain `IndexWriter`, whose callers (replay, tombstones, commit, merge admission, native flush) all hold `&mut IndexWriter`.

## Decision

- The shard of an enabled index writes through the plain writer. lucene-rust gains `IndexWriter::set_buffer_partition`: the buffer flushes when the named partition changes, so each segment holds one partition and records it.
- The partition is the grouping field's value in the document source (else the default `-2`, as stock). A delete's tombstone takes the default.
- The setting `index.context_aware.enabled` is a persisted index setting, default off, static (set at create), read when a shard opens. `context_aware_grouping` is refused unless the create sets it.
- Slice 1 flushes at every change of partition. A stream that alternates partitions makes one segment per run. That is a measured-later downside, which is why the setting stays off by default and why per-partition buffers inside the plain writer (flush together at refresh) are the next slice, not part of this one.

## Rejected

- Moving the shard onto `ConcurrentIndexWriter`: a second code path through replay, takeover, tombstones, merge admission and native flush.
- A writer per partition (stock's `CompositeIndexWriter` shape): a writer's overhead and memory per partition, rebuilt on takeover.

## Cost

- S3: a refresh publishes one segment per partition run instead of one segment. PUTs scale with the runs written between refreshes, not with documents or indexes; no LIST; round-trip depth unchanged. Indexes with the setting off are unchanged.
- CPU: an enabled index parses each source's JSON once more to read the grouping value. The cost is measured in the spec's AC-9; an index that sets none pays nothing.
- Memory: the extra parse tree is bounded by the source and freed on return; one buffer, so the existing indexing-buffer accounting is unchanged.

## Risks

- Interleaved small writes make many small segments, raising PUTs and merge work. Mitigation: the setting is off by default, and the next slice buffers per partition.
- A grouping value that is high-cardinality (a tenant id) multiplies segments. The spec's `index.context_aware.max_partitions` bound is not built in slice 1.

## Addendum: the grouping script

`context_aware_grouping.script` is evaluated by the writer on each write and again on replay, through a `GroupingScript` the node injects (the writer does not depend on the Painless engine). The partition is never stored in the WAL, so a script must be a pure function of the field's value; a mapping update may not change it, and it is compiled when the mapping is accepted. A live script failure refuses the write (400 `script_exception`); a replay failure takes the default partition so a takeover never stops. Two independent reviews agreed on this over stamping the partition into the WAL record.
