# 0220: An index moves into another online, whole or by a query, with no Java plugin

**Status:** Accepted after two independent design reviews, 2026-12-26, which agreed on every question; their blocking findings are folded into the decision below. Brief and review record: `/mnt/project-files/index-migration/design.md` (project files), "Decision".

## Context

The owner asked for index-to-index migration inside one cluster, of a whole index or of a subset (one tenant out of a shared index), while writes go on, with nothing installed on Java nodes, and for the same across serverless clusters, index-level, scaling to millions of followed indices through a bounded number of streams.

Prior art: Atlassian's AOSC (`atlassian-labs/opensearch-aosc`, a Java plugin) backfills each source shard, replays its operation history (`newChangesSnapshot`, retention leases), write-blocks the whole source for 2 to 30 s, compares counts and swaps one alias. It migrates whole indices only and keeps its state in cluster state. Here: stock `_reindex` copies by query with no catch-up ([node-reindex](../specs/node-reindex/SPEC.md)); the M3 switch moves a whole stock index to `hybrid` ([stock-switch](../specs/stock-switch/SPEC.md)); the unit split mover ([ADR 0110](0110-adaptive-shards-split-online-from-the-published-commit.md)) already moves part of a live hybrid unit: pin the unit's records in the writer's own node log, copy from a published commit, read the tail past its checkpoint, hold writes, forward held writes to the halves, switch by CAS. Cross-cluster replication ([ADR 0085](0085-cross-cluster-replication-copies-published-segments-between-object-stores.md)) copies published segments and polls each shard's manifest, capped at 2,000 shards.

## Decision

1. **A migration is a job on a Rust node**, `POST /_serverless/migrations/{id}` naming `source`, `target` (existing), optional `query` (the subset), `mode` (`copy` or `move`), optional `transform` (Painless, `ctx.op` index/noop/delete), `cutover` (`alias`, `fence`, `hold_millis`, `wait_for_signal`) and `conflicts`. `GET` reads it, `_signal/{name}` and `_cancel` act on it. Not a stock API.
2. **Its record lives in the serverless catalog** (the bucket registers or the state role), never in Java cluster state. Every phase change and per-shard cursor is a conditional write on it; the CAS fences a paused runner's record writes. Record writes happen at phase changes and every `serverless.migration.checkpoint_bytes` copied: requests scale with bytes, never with elapsed time.
3. **First source: a Rust-held `hybrid` index on the S3 write log** (adapter A). The quorum log is refused (`pin()` refuses it); stock-held sources come later, with a write block as their only fence.
4. **Each source shard's worker runs on that shard's writer**, as the split mover does: pin the shard's records, take a published commit C, copy the documents of C that match `query` into the target (document copy; a segment-level filtered copy is a later, measured option), then read the pinned tail past C's checkpoint in rounds until under `serverless.migration.converge_ops`. A long copy bridges commits (C1, then C2 filtered by `_seq_no` above C1's checkpoint) instead of one long pin. A pin that lapses (takeover, restart, its time or its byte bound) restarts that shard from the new owner's latest commit, with a full re-copy and a pass deleting target documents absent from the source subset.
5. **The subset rule** applies to every replayed record: an index whose new source matches `query` is indexed in the target; one that no longer matches is a delete in the target; a delete is a delete. `query` is limited to `term`, `terms`, `range`, `exists` and `bool` over keyword, numeric, date and boolean fields with no `now`, so the copy (Lucene) and the replay (one document) decide alike.
6. **Writes to the target carry the migration's generation.** The target applies one only if newer, by source `(primary_term, seq_no)` as external version (`external_gte`), and keeps deletes at least the replay window. Cutover seals the generation in the target's descriptor, and the target refuses any later bulk of that generation, so a stale runner's in-flight delete cannot remove a write made after cutover.
7. **Fence: hold, then forward.** The source writer holds the shard's writes for at most `hold_millis`; the worker reads the final tail; the alias moves; the held writes are then re-planned item by item through the subset rule and the transform into the target, the rest into the source. Nothing held is released into the source unchecked. A hold past `hold_millis` abandons the cutover, releases the writes to the source unchanged, and retries later. `fence: block` refuses writes instead (retryable), for callers who prefer it.
8. **Cutover moves aliases (`_aliases`), then guards the source.** For a filtered tenant alias the filter is dropped on the target. After the move, the source writer refuses (retryable) or forwards writes that match `query` for the alias propagation window, and through all of `move` cleanup. A listed source and an unlisted target are changed in order: add the target alias, then remove the source's, the guard covering the gap.
9. **Move cleanup deletes only `_seq_no` at or below the per-shard fence checkpoint**; anything above it that matches `query` is reported, never deleted.
10. **Validation** compares the source subset count with the target count inside the fence, before the cutover, against the transform's own counts when it skips or deletes. As built: the source is counted by an indexed count of the subset query on its held shards, the target by its live documents; the target starts empty and the query's fields are mapped alike on both sides.
11. **Cross-cluster replication, index-level only, scales by streams:** followed indices hash into `serverless.replication.streams` workers, each polling its indices' manifests round-robin under a request budget, so cost is bounded whatever the index count and an idle index's lag grows with indices per stream (100M shards over 64 streams at 100 GETs a second is about a 4.3 h sweep). Tailing the leader's node logs is rejected: a leader trims them at each publish. A change signal piggybacked on what the leader already writes (lease renewal or log headers) is the candidate for lower lag, in its own ADR. Cross-cluster moves are whole-index only and come after; their fence is a block on the leader.
12. **Settings** (persisted cluster settings, dynamic; per-migration overrides): `serverless.migration.max_shards_per_node` (1), `.max_running` (4 a node), `.hold_millis` (5000), `.converge_ops` (500), `.max_rounds` (1000), `.bulk_docs` (500), `.bulk_bytes` (4 MiB), `.checkpoint_bytes` (64 MiB), `.pin_millis` (1,800,000), `.max_pinned_blobs` (1,048,576 log blobs) and `.guard_millis` (300,000). No on/off switch: the route does nothing until called (principles, switches).

## Costs

Per source shard of `s` segment blobs: about `s` GETs to restore C once per bridge; the tail reads the split mover's row (one header GET per log blob holding the shard's records, one slice GET when it holds records past the checkpoint); target writes as any write; the record's conditional writes per phase and per `checkpoint_bytes`. No LIST. While a pin holds, the node's log blobs from the pin on stay stored, bounded by `max_pinned_blobs`; past it the migration bridges to a newer commit or fails.

## Consequences

- A tenant moves out of a shared hybrid index with a hold of seconds and no client error, which AOSC cannot do.
- Rollback after cutover is another migration (target back to source), as in AOSC.
- Stock-held sources get only whole-index or blocked moves until a Rust member can hold a replica of a stock shard (ADR 0218 M4).
- The pin keeps the whole node's log, not only the source shard's, for the pin's life: bounded, not free.

## Alternatives rejected

- **The AOSC plugin, or a port of it on Java nodes**: the owner ruled out Java plugins; its state is in cluster state; it cannot move a subset.
- **A whole-index write block for a partial move**: stalls every other tenant of the index.
- **A routing record per tenant at the front instead of aliases**: a new routing layer; aliases already carry filters and routing.
- **Op-level replication from the leader's logs across clusters**: the records are trimmed at each publish.
