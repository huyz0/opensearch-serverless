# 0111: A commit manifest carries its live document count

**Status:** Proposed

## Context

Nothing in the object store says how many documents an index holds, so `min_doc_count` on an index state management transition or rollover is refused 400 at put, `_cat/indices` has no `docs.count` and `_cat/shards` no `docs`. Counting by search (`_count`, ADR 0092's in-process call) opens searchers and reads segments for each check, a cost that grows with indices and elapsed time, which the S3 invariants forbid for an idle index. The writer already uploads one commit register value per commit, the manifest, and holds the commit's open reader at that moment, so the count is free there.

Two independent reviews of where the count should come from agreed on the key below and on rejecting a search per check and a separate count blob (an extra PUT per commit, and a blob the Java shell does not expect).

## Decision

The manifest gains one optional key, `docs`: the number of live documents in the commit's segments (the sum of each segment's live count, nested child documents included), written by the Rust writer after `lengths` and `digest`. A reader of the manifest treats a missing key as unknown, never as zero: a manifest the Java wrote, or one from before this change, has none.

- `oss_format::CommitManifest` carries `docs` (negative when absent), and `encode_with_docs` writes it; `encode` and `encode_with_digest` write none.
- `Shard::live_docs()` sums `SegmentReader::num_docs` of the reader the last refresh opened, as `pruning_digest()` reads the same reader, and the writer's publish takes it from the same snapshot and gives it to the publisher beside the digest.
- It is written on every commit the Rust writer publishes; no setting, because the key is a few bytes and costs no request and no reader work (the Switches rule: no downside, no switch).

The Java reads the manifest with unknown keys skipped, so it needs no change to read a manifest with `docs`; a Java writer does not write it, and every consumer treats that as unknown. The matching Java change (huyz0/OpenSearch) is for its writer to write `docs` and is not required for correctness.

How the index state management runner learns that a count reached its threshold is a separate decision, recorded when it is built: the reviews differed on a threshold watch evaluated where the writer already hands the manifest to its readers (no request) against the runner reading each shard's register on a decaying cadence (a request per shard per check), and the first is the one the invariants allow.

## Consequences

- Easier: `docs.count`, `docs` per shard and `min_doc_count` all read one number that exists at no request cost; it can lag the buffered writes of the commit interval and never runs ahead of what is durable.
- Harder: an index's count is known only from a Rust-written commit; an index last committed by a Java writer shows unknown until the Rust writer commits it. A delete lowers the next commit's count; a reader of two manifests never assumes the count only grows.
- Not changed: no request, no blob, no register; the key adds a few dozen bytes to the commit register value.

## Alternatives rejected

- A count by search per check: a request per index over time (see Context).
- A separate count blob per commit: one more PUT per commit and a blob the Java does not expect.
- A counter held on a node: nodes own nothing, and a restart would lose it.
