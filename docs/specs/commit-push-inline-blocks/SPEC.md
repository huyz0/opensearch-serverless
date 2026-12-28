# A commit push carries the blocks of its new files

## Serves

[reader-commit-push](../reader-commit-push/SPEC.md) and [node-commit-push](../node-commit-push/SPEC.md), which list "pushes carry no inline blocks" as not done; invariant I-4's neighbour, the read-latency goal. The Java shell already does this (`CommitPush.newBlocks`, `serverless.search.commit_push.inline_bytes`, 1 MB, 0 turns it off); this ports it, with a cap that follows free cache.

## Change

A reader that takes a push drops its open shard, and its next search reopens on the pushed commit: the descriptor GET and one merged ranged read of the new segment's opening files, two rounds. The writer built those bytes a moment ago. It sends the head, footer and term-dictionary index pages of each new file along in the push's existing `blocks` field (already in the wire), and the reader stores them in its page cache before the reopen, so the reopen finds them.

- Writer: after a publish, for readers that said at the last push they hold the shard open and are not in another zone, the pages of the commit's new files that were not in the previous push, up to `serverless.search.commit_push.inline_bytes` per push (default 1 MiB, 0 off). Index and footer pages go before data pages. The cap is lowered to a share of the reader's free page-cache budget when the reader's last answer reported one (see Open questions). Bytes come from the writer's own copy: no request to the object store.
- Reader: each block is `insert_page` into the page cache before the shard is let go; a page already held is not replaced; a block whose key it cannot read is dropped.
- Block key: `<file cache key>#<page number>`. The Java shell's keys name its own block cache, so a Rust writer sends blocks only to Rust readers; a Rust reader drops a key that does not parse.

Not changed: the wire, the mailbox, the reopen, the tail overlay, what a reader does with no disk tier (see Risks).

## Acceptance criteria

- AC-1: with the setting on, a push of a commit with a new segment followed by a search on a reader that holds the shard costs no object-store request for the segment's opening pages (the meter shows the descriptor GET at most).
- AC-2: with the setting at 0 the push carries no blocks and the search costs what it costs today (descriptor GET and the opening read).
- AC-3: a push never carries more than `inline_bytes` of blocks, index and footer pages first.
- AC-4: a block already held is not replaced; a block with an unreadable key, or a page that does not fit a slot, is dropped without error.
- AC-5: blocks go only to readers whose last answer said the shard is open, and not across zones.
- AC-6: the writer makes no object-store request to build the blocks.

## Test plan

AC-1, AC-2: `crates/node/tests/it/` with the Java latency profile at 20 ms a request; fails first because no block rides along. AC-3 to AC-5: unit tests over the block builder and the receive side. AC-6: the meter around a publish with the setting on and off.

## S3 request budget

PUT, LIST, HEAD: none. GET: down by the opening read on the first search after a refresh (a new `search.refresh.requests` row, enforced, with the baseline recorded before the change). Transport: up to `inline_bytes` per push per reader, one message that is already sent. Idle shards send nothing.

## Switch

`serverless.search.commit_push.inline_bytes` (node scope, `OSS_COMMIT_PUSH_INLINE_BYTES`), default 0 until the measured gain on the first search after a refresh is in the PR, then 1 MiB if the push's transport cost and p99 are within 5 percent.

## Risks

- Pages the search reads live in the resident mapping, and `insert_page` stores only into the disk tier. A node with no `OSS_PAGE_CACHE_DIR` has nowhere to put a block, so the gain is zero there until the mapping can be filled from a block. Measure on a node with the tier before claiming a number.
- Mixed fleets: a Java reader would store a Rust-keyed block uselessly; the writer therefore sends blocks only to peers that report a Rust build.
- A reader that never searches the shard again wastes up to `inline_bytes` of transport and cache per push; the open-reader rule bounds it to readers that answered "open".

## Open questions

- Does the reader's answer carry free-cache space? The Java's does not; the free-cache cap needs a field or a node-local estimate.
- Where does the writer hold the bytes after upload: kept in memory, or read back from its local copy?


## Amendment: the push carries files, not page blocks

Findings after the reader side merged (#1491), measured on the emulator at 20 ms a request (`crates/reader/tests/it/prefetch_costs.rs`, provisional): a cold open is 43 requests at depth 7 with the disk tier at a page, and its first search 10 requests at depth 2, 42 ms. The page-keyed design above cannot be built: a page's cache key carries the store version, the reader's page size and codec, none of which a writer knows.

What a reopen after a push reads is the open prefetch's round (`crates/reader/src/prefetch`): every small or pinned file of the commit, merged per blob, straight from the store, not through the page cache. Pushing only the new segment's bytes leaves the old segments' ranges in that round, so its depth does not change. The round is gone only when every picked file is held locally. So:

- **Writer:** the push carries `(file name, offset, bytes)` for the new files the open prefetch would pick (files of at most a page, and pinned extensions), under `serverless.search.commit_push.inline_bytes` (default 0), read from the writer's local directory (no object-store request). It also carries the head and tail 256 KiB of the larger new files for the engine's staged ranges (lucene-rust `CachedBlobDirectory::stage_range`, #689), which serve the opening page fetches.
- **Reader:** keeps the files its last open primed, keyed by blob key, offset and length (a blob is immutable, so that identity is exact), for the reopen after a push, charged to `open_indexes` and dropped with the pushed commit's ten-second wait; the new files come from the push. An open whose picked files are all held skips the prefetch round: descriptor GET, then the search's page round.
- **Budget:** the cold rows stay; a new `search.refresh.round_trips` row (exact) pins the reopen at two rounds with the switch on and three with it off.
- **Cost to weigh:** up to 8 MiB retained per shard that was just pushed (bounded by the open-prefetch cap, charged to `open_indexes`), and up to `inline_bytes` of transport per push per reader that holds the shard. Default 0 until the measured gain is in VERIFIED.md.

## Outcome: the writer's bytes are not built

[open-prefetch-resident](../open-prefetch-resident/SPEC.md) came first, on the reviewers' rule to build the push's bytes only if a round remained. After a real refresh with a disk tier (`push_read.rs`, provisional, file store), the search that follows a push makes 2 requests, down from 6: the pushed commit's descriptor, which the push already points at, and the new segment's one prefetch range. What the writer's bytes could still save is that one range read, at the cost of a wire field, a per-push transport charge to every reader holding the shard, retention for the ten-second wait, and a staged-range path for files the engine reads whole. A reader with no disk tier gains nothing from either. So the push stays what it is and `serverless.search.commit_push.inline_bytes` is not added; the reader-side `push_blocks.rs` that #1491 merged stays unused until a measurement shows the one read matters. lucene-rust `stage_range` (#689) stays as a tested building block.
