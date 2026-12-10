# Merge copy amplification

## Serves

Item 9 of the EBS plan (/mnt/project-files/design/ebs-plan.md): "a merge policy for EBS indices, with fewer and larger merges; pace merge copies apart from refresh copies". The EBS brainstorm's con: every merge makes each copy fetch the merged segment, and merge policy and copy rates interact ([ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md)).

## What exists

- A shard merges inside its in-memory directory after a refresh, synchronously on the shard's path, under a try-acquired node permit and a memory reservation; the next publish uploads the merged segment and the manifest drops the replaced ones ([writer-segment-merge](../writer-segment-merge/SPEC.md)).
- The policy is Lucene's tiered policy with node-scope settings only: `serverless.writer.merge.segments_per_tier` (8, 2 to 64), `max_merge_at_once` (10), `max_merged_segment_mb` (64, at most 1,024), read at node start; a per-index override was left as a follow-up. Stock's per-index keys (`index.merge.policy.segments_per_tier` 10, `max_merge_at_once` 10, `max_merged_segment` 5gb, `floor_segment` 2mb) are not read.
- A publish under copy confirmations sends each holder what the commit adds to the set it last confirmed (`copy_gate/plan.rs`); a merge that dropped a file sends the whole list, which the holder answers by copying only what it lacks. So every merged byte is copied once to every holder (and to every reader's local copies that open the shard): GETs, holder disk writes and, in EBS-only mode, cross-zone bytes.
- A holder copies per-publish asks on its writers' lane at `indices.replication.max_bytes_per_sec`, and drain and repair asks (`BULK`) on a lane of their own under one two-class pace: per-publish first, bulk at least a quarter of the rate ([ebs-recopy-time](../ebs-recopy-time/SPEC.md)). A per-publish ask's deadline is `start + bytes / replication rate`, at most 60 s.
- Nothing counts merged bytes against flushed bytes. The engine's default `floor_segment_size` is 16 MiB (everything under it scores as one level), the merge factor is `min(max_merge_at_once, segments_per_tier)` (8 by default), and a segment past half the cap (32 MiB) is never merged again (`mergeable`), so a byte is rewritten at most about log_8(32 MiB / flushed segment size) times: about 3 for 100 KiB refresh segments. A guess until measured.
- Found by the reviews: the `serverless.writer.merge.*` values are read from `OSS_WRITER_MERGE_*` at boot (`boot/config.rs`), not from persisted settings; the keys are only registered. A shard's `MergeSettings` are cloned at open (`writer/slot.rs`, `merging_for_open`). A node runs one merge at a time (`NodeMergeGate`). A merge runs only while a shard has more than `segments_per_tier` segments, and soft-deletes retention is `None`, so merges keep soft-deleted documents. A merge often replaces a segment a refresh just wrote before it is uploaded (writer-segment-merge AC-9), so flushed plus merged bytes overstate what is copied. A holder fetches a merged segment in runs of up to 16 MiB (`held_runs.rs`): a 64 MiB merge is about 4 GETs a holder. Readers copy from peers first ([ebs-peer-reads](../ebs-peer-reads/SPEC.md)), so their merged bytes are mostly peer bytes; reader copies fetch merged segments in every storage mode, not only `ebs`.
- A per-publish ask's deadline is `min(round deadline + bytes / replication rate, start + 60 s)`, the round deadline `start + min(budget, confirm timeout)` (10 s by default) ([ebs-confirm-timeout](../ebs-confirm-timeout/SPEC.md)).

## Options reviewed

**M1. Measure first.** A writer-level measurement (an ignored release test in oss-writer, no fleet): one shard, steady ingest with a refresh every K documents, at record sizes 200 B and 4 KiB, under `segments_per_tier` 8, 16, 32 and `max_merged_segment_mb` 64 and 512. Print bytes flushed, bytes written by merges, the ratio (merge amplification), the segment count at the end and its maximum, and the copy bytes a holder would fetch a byte ingested (flushed plus merged). Provisional.

**M2. The policy.**
- (a) Keep the node-scope settings as they are.
- (b) Read stock's per-index keys `index.merge.policy.segments_per_tier`, `index.merge.policy.max_merge_at_once` and `index.merge.policy.max_merged_segment` (dynamic, from the writer's index cache with no request), each falling back to the node's `serverless.writer.merge.*`; any storage mode. A compatibility gain on its own; `floor_segment` and the rest stay unread (stock's 2mb floor against the engine's 16 MiB one is a separate question).
- (c) (b), and a different node default for indexes whose copies are confirmed (`ebs`, or a publish gate on): `segments_per_tier` chosen by M1 so merge amplification falls by at least a third while the end segment count stays within the 24 a commit is held to ([writer-segment-merge](../writer-segment-merge/SPEC.md) AC-1), or no change if M1 shows no such point.

**M3. Pacing merge copies.**
- (a) Nothing: with the 64 MiB cap a merged segment is at most 64 MiB, half a second at the default 128 MiB/s; one holder worker carries it while the others serve other shards.
- (b) The writer marks the copy ask of a commit that follows a merge `BULK` (bulk lane and bulk class at the holder) when its missing bytes pass a bound (`serverless.copies.confirm.merge_bulk_bytes`, default 0: off), and prices that ask's deadline at the bulk floor as `keep()` does. Other shards' refresh copies then keep three quarters of the pace while a large merge copies; the merging shard's own publish waits longer.
- (c) Pre-copy merged segments before the commit names them, through Lucene's merged-segment warmer (stock's merged segment warmer for segment replication does this). Merges here run on the shard's path, so a warmer that waits for copies would hold the shard's writes for the copy's time; it needs background merges first.

**M4. Order.** M1 on today's code; then M2 as the reviews pick; M3 only if a measurement (the re-copy rig's gated-publish p99, with a shard merging up to the cap beside steady refreshes) shows other shards' publish p99 rise past 10% while a merge copies.

## Decision

Decided 2026-12-10 by two independent design reviews, which agreed on M1 (amended), M2 (b), M3 (a) and M4, and a tie-break on two details of M2 (b), each two to one.

- **M1, amended.** The cells raise `max_merge_at_once` with `segments_per_tier` (8/8, 16/16, 32/32), or they barely differ; `max_merged_segment_mb` 64 and 512; updates 0% and 50% of writes (retention `None` keeps soft-deleted documents, which every rewrite carries); final shard sizes fixed (16 MiB and 256 MiB of source; most shards at the target scale are small); record size 1 KiB; a refresh every K = 200 documents. Copy bytes are counted as a holder would fetch them: the bytes of the files each commit adds to the previous commit's set, summed over commits (what `plan()` sends), not flushed plus merged. Also printed: holder GETs a MiB ingested (each commit's added bytes in runs of at most 16 MiB), blob PUTs a MiB ingested, and the segments and files of the last commit (a reader's cold-open GETs). Reader copies fetch the same added bytes; reported once, said to apply to readers in any mode.
- **M2 (b).** Read stock's `index.merge.policy.segments_per_tier`, `max_merge_at_once` and `max_merged_segment` per index (dynamic, from the writer's index cache, no request), each falling back to the node's setting; any storage mode; reaching open shards through a resolver closure, as `index.serverless.copies.spare` reaches the copy gates (R3-ii), not through `MergeSettings` cloned at open. **Tie-break:** a value stock refuses gets stock's 400; a value stock accepts but past the node's bound is stored and read back as given, and clamped where the policy is built (memory: a merge reserves twice its size), with a **Differs:** line (so a stock template's `max_merged_segment: 5gb` works, merging at the 1 GiB cap). `index.merge.policy.floor_segment` and `deletes_pct_allowed` are accepted and stored but not read yet (the engine's 16 MiB floor stays; a **Differs:** line says so). The node's `serverless.writer.merge.*` values move from `OSS_WRITER_MERGE_*` to the persisted settings they are registered as (the settings rule), read at shard open as today.
- **M2 (c) rejected:** the 24-segment bound is a test of tiny segments, not a global bound (a 10 GiB shard holds about 160 segments at the cap whatever the tier); a higher tier trades copy bytes for files at rest (more GETs for every reader and cold open), and a default that depends on storage mode is a hidden change. EBS users set the per-index keys. Revisit only if M1 shows cost a MiB ingested (copy bytes and requests) falling by a named margin with files a commit not rising.
- **M3 (a).** One merge a node at a time, at most 64 MiB by default (about 4 GETs and half a second of one holder worker). (b) only on rig evidence and default 0; (c) needs background merges and early uploads (an orphan PUT if a merge is discarded), a separate ADR.
- **M4.** M1 on today's code, then M2 (b). M3's trigger: the re-copy rig with one shard merging at the 1 GiB cap (the largest an index can now ask) beside 8 shards refreshing; gated-publish p99 of the refreshing shards over the merge copy's span, 3 repeats, against the same cell without the merge: M3 (b) is built if the median p99 rises past 5% (the principles' write p99 bound).

## Acceptance criteria

- AC-1: the M1 measurement (an ignored release test) prints, per cell of the amended matrix, bytes ingested, flushed and merged, copy bytes (files added a commit) a MiB ingested, holder GETs and blob PUTs a MiB ingested, and the last commit's segments and files, marked provisional, run on today's code; RESULTS.md records it.
- AC-2: an index's `index.merge.policy.segments_per_tier`, `max_merge_at_once` and `max_merged_segment` are checked at create and on update with stock's bounds (a value stock refuses answers 400), read back as given, and an update reaches a shard already open at its next merge (test); a value past the node's bound merges at the bound (test pins the clamp); an index without them merges as today (existing merge tests unchanged); `floor_segment` and `deletes_pct_allowed` are accepted, read back and change nothing (test); no request is added (`write.merge.requests` exact).
- AC-3: the node's `serverless.writer.merge.*` are read from persisted settings, `OSS_WRITER_MERGE_*` warned and ignored as the settings rule says; existing merge tests pass.
- AC-4: the M3 trigger cell runs (3 repeats, medians printed); M3 (b) is built only if the median p99 rises past 5%, and then with its bound 0 every copy gate test passes unchanged, and past the bound a merge commit's ask carries the bulk mark and lane header with its deadline priced at the bulk floor.

## Slices

- MC-i: the M1 measurement and RESULTS.md (AC-1).
- MC-ii: node merge settings persisted (AC-3), then the per-index keys with the resolver (AC-2).
- MC-iii: the M3 trigger cell; M3 (b) only if it shows the rise (AC-4).

## As built

- MC-i: `crates/writer/tests/merge_measure.rs`, numbers in [RESULTS.md](RESULTS.md). Copies cost 2.3 to 9.3 bytes a byte ingested, mostly merges; a higher tier cuts copy bytes (-18 to -54% at 32/32) but raises files at rest and, with updates, PUTs and GETs (one live-docs blob a touched segment each publish); a 512 MiB cap costs 28 to 50% more copies than 64 MiB. M2 (c)'s revisit condition is not met, so no storage-mode default changes.
