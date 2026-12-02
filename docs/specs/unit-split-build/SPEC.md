# Unit split build: the two halves of a unit, from its published commit

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md), slice 2: build and publish the two halves of a planned split as the Java's `UnitSplitBuilder` and `HalfFilter` do, so the split mover of slice 3 has halves to catch up and swap in. Builds on [shard-modes](../shard-modes/SPEC.md).

## Change

- `oss_writer::split::build(store, base, index, layout, split, mapping, scratch, buf, now_millis)` takes a split planned with `UnitLayout::plan_split` (the caller plans it, and records it pending in slice 3), checks its retired unit is a unit of `layout`, restores the unit's published commit into an on-disk scratch directory (never through its owner, so the unit keeps taking writes and searches), and builds each half as a fresh index filled by lucene-rust's `add_indexes_filtered` over the restored segments: postings, doc values and stored fields are copied, nothing is re-analysed.
- A half keeps a document when it is hard-live, not soft-deleted (`__soft_deletes`), and its routing value (the stored `_routing`, else the id decoded from the stored `_id` as `Uid.decodeId`) hashes into the half's range. A document with no stored id (a nested child) takes the decision of the next document that has one, so a block is never cut; trailing documents with no id are dropped, as the Java's.
- Each half's commit carries the parent commit's user data unchanged (`local_checkpoint`, `max_seq_no`, `history_uuid`, `translog_uuid`), so a writer that opens a half continues the parent's sequence numbers and replays the node log from the parent's checkpoint. The half is opened with the shard writer's codec for `mapping` (the k-NN codec for an index with vector fields).
- Each half is published under its unit id at term 1 with **no writer recorded** and no node-log position (`ShardPublisher::publish_unowned`, the Java's `publish(store, BUILD_TERM, null)`), so the first writer to take the half at term 1 publishes over it instead of being fenced as a second writer. No pruning digest is written, which rules nothing out (the Java's `PruningDigest.EMPTY`).
- The scratch directories are `PagedFsDirectory`: the parent's files are read through the demand pager under its budget, never whole into memory. What the build holds beyond the pager (a bit a document for each half's keep set and for a segment's soft deletes, and the engine's four-byte list of a segment's hidden documents for the largest segment) is asked of the node's merge gate before any read of documents, refused rather than waited on. On disk the build peaks at about two and a half times the parent (the parent, its copy into the half being merged, and the halves).
- The build returns the split, the parent's restored term and generation, each half's document count and published generation, and the parent's local checkpoint.
- Not changed: routing, the descriptor, the parent's register and head (slice 3 moves routing and retires the parent). Writes the parent took after its last publish are not in the halves; slice 3 replays them.

## Acceptance criteria

- AC-1: from a parent of 200 documents (some with custom routing, 30 deleted, 20 updated so their old versions are soft-deleted, spread over several segments, one segment fully deleted), the two halves hold exactly the parent's live documents, each where `UnitLayout::unit_for_routing` of its routing value (routing, else id) puts it after the split: the sets are disjoint, their union equals the parent's live ids, and no deleted or superseded version is in either.
- AC-2: a parent with nested blocks: each half holds every child of each parent document it keeps, and no child of one it drops (the half's child count equals the sum of the kept documents' children).
- AC-3: each half's commit user data equals the parent commit's; `Built::checkpoint` is the parent's `local_checkpoint`; a `Shard` opened over a restored half gives its next write the sequence number after the parent's `max_seq_no`.
- AC-4: each half's manifest has term 1 and no `writer`; a `ShardPublisher` publishing as `node-1` at term 1 over it succeeds, and publishing a second unowned build over that refused (`Foreign`). The parent's register keeps its generation.
- AC-5: a split whose retired unit the layout does not hold, and a unit that has published nothing, are refused with no PUT made and no half published.
- AC-7: a build the gate does not grant its reservation is refused (`Refused` naming the bytes) with nothing published; the same build granted exactly that reservation completes.
- AC-8: an unowned publish whose swap loses to another unowned commit at the same term is `Stale`, never taken as its own (the Java's `writerId != null` rule), so a losing build cannot report a commit another build made.
- AC-6: the build's requests: exactly 1 register read plus one ranged GET per parent blob, and per half one register read (the publish's fence), one segment blob PUT (the merge makes one segment) and one register create; no LIST, no DELETE, no HEAD.

## Test plan

- AC-1 to AC-8: `crates/writer/tests/it/split_build/` on the in-process emulator, the parent built and published through `Shard` and `ShardPublisher` as a writer does, the halves read back by restoring them.
- `decode_id`'s round trip through `encode_id` for every id kind: unit tests in `crates/doc/src/lucene/uid_decode.rs`.
- Mutants over the diff.

## S3 request budget

| Operation | Requests |
|---|---|
| one split build of a unit with `s` segment blobs | 1 register GET + `s` ranged GETs (restore), then per half 1 register GET + 1 segment blob PUT + 1 register create: `s + 3` GETs and 4 PUTs |
| any other path | 0 (nothing calls the build until slice 3) |

Once per split, which happens once per `max_unit_bytes` of growth (slice 4): it scales with bytes, never with time or documents. CPU: one pass over each parent document's stored `_id`/`_routing` (stops at those fields) and one merge per half, off any request path.

## Switch

None here: nothing calls the build until slice 3's manual endpoint, and slice 4's trigger is off by default.

## Risks

- `add_indexes_filtered`'s `keep` is the whole live set, so a keep that forgot the parent's deletes would bring deleted documents back. AC-1 deletes and updates documents and counts.
- Segment order: `keep` names a segment by its place in the source's latest commit. The build maps by segment name from `segment_infos::read_latest`, not by the reader's order, so a reader that skipped an empty segment could not shift the sets. AC-1 includes a fully deleted segment.
- A 30 GiB unit does not fit memory: the scratch is a `PagedFsDirectory` (lucene-store's `FsDirectory` reads a file whole on open, so it is not used), restore streams each blob through one bounded buffer, and the rest is reserved (AC-7). The engine's merge working set is not reserved separately; it is the same merge the shard writer runs.
