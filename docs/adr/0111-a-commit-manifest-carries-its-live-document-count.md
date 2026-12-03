# 0111: A commit manifest carries its live document count

**Status:** Accepted

## Context

Nothing in the object store says how many documents an index holds, so `min_doc_count` on an index state management transition or rollover is refused 400 at put, `_cat/indices` has no `docs.count` and `_cat/shards` no `docs`. Counting by search (`_count`, ADR 0092's in-process call) opens searchers and reads segments for each check, a cost that grows with indices and elapsed time, which the S3 invariants forbid for an idle index. The writer already uploads one commit register value per commit, the manifest, and holds the commit's open reader at that moment, so the count is free there.

Two independent design reviews (subagents briefed with the problem and the rules, not an answer) agreed on the key below and on rejecting a search per check and a separate count blob (an extra PUT per commit, and a blob the Java shell does not expect); two further reviews of the diff found that a takeover's publish and a stale count left on a publisher needed fixing, both fixed.

## Decision

The manifest gains one optional key, `docs`: the number of live documents in the commit's segments (the sum of each segment's live root documents: nested child documents are left out, as `docs.count` leaves them), written by the Rust writer after `lengths` and `digest`. A reader of the manifest treats a missing key as unknown, never as zero: a manifest the Java wrote, or one from before this change, has none.

- `oss_format::CommitManifest` carries `docs` (negative when absent), and `encode_with_docs` writes it; `encode` and `encode_with_digest` write none.
- `Shard::live_docs()` sums each segment's live root documents of the reader the last refresh opened, as `pruning_digest()` reads the same reader, and the writer's publish takes it from the same snapshot and gives it to the publisher beside the digest.
- It is written on every commit the Rust writer's routine and forced publishes and a takeover's replay publish (the shard's `ShardEngine::publish`); a commit adopted as it was logged keeps the manifest it was logged with, and a commit by the split or hand-over path writes none, so an index shows unknown until the next routine commit. There is no setting, because the key is a few bytes and costs no request and no reader work (the Switches rule: no downside, no switch).

The Java reads the manifest with unknown keys skipped (`CommitManifest.fromStream`, `default -> parser.skipChildren()`, huyz0/OpenSearch `feature/serverlessshell`), so it needs no change to read a manifest with `docs`, and an older Rust node skips it the same way; a Java writer does not write it, and every consumer treats that as unknown. The matching Java change (huyz0/OpenSearch) is for its writer to write `docs` and is not required for correctness.

How the index state management runner learns that a count reached its threshold is a separate decision, recorded when it is built: the reviews differed on a threshold watch evaluated where the writer already hands the manifest to its readers (no request) against the runner reading each shard's register on a decaying cadence (a request per shard per check), and the first is the one the invariants allow.

## Consequences

- Easier: `docs.count`, `docs` per shard and `min_doc_count` all read one number that exists at no request cost; it can lag the buffered writes of the commit interval and never runs ahead of what is durable.
- The Rust reader refuses a manifest whose `docs` is not a non-negative integer, as it does for `term`: the key is defined by this record, and only this writer writes it.
- The count is of root documents, as `_count` and the plugin's `docs.count` are: nested children are subtracted per segment from the `_nested_path` field's document count (one lookup, none for a segment with no child) and, only for a nested segment with deletions, by counting the live documents that hold `_primary_term` (a bit per document). Measured in release, 20,000 documents of five children: 21 ns a count with no deletions, about 1 µs with a tenth deleted, provisional. The first revision of this ADR counted children and read high; the manifest's meaning is unchanged for an index with no nested field, and a manifest written before the revision keeps its higher number until the shard's next commit.
- Harder: an index's count is known only from a Rust-written commit; an index last committed by a Java writer shows unknown until the Rust writer commits it. A delete lowers the next commit's count; a reader of two manifests never assumes the count only grows.
- Not changed: no request, no blob, no register; the key adds a few dozen bytes to the commit register value.

## Alternatives rejected

- A count by search per check: a request per index over time (see Context).
- A separate count blob per commit: one more PUT per commit and a blob the Java does not expect.
- A counter held on a node: nodes own nothing, and a restart would lose it.
