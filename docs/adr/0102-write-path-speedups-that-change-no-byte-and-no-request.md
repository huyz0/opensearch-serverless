# 0102: write-path speedups that change no byte on disk and no request

**Status:** Accepted

## Context

A profile of the write path (callgrind over `Shard::index`, wall-clock benches under `crates/*/benches`, and a booted node taking bulks on the fs store) found four places where work was repeated or waited on for no reason. Four PRs touched paths the risk list marks high (`crates/format/src`, `crates/writer/src`, `crates/blob/src`); none changes a byte of any blob, a request count or a default.

1. **Record escape and replay parse** (`crates/format`): the write-log record's string escape and its parse ran a byte at a time (400 MB/s encode, 378 MB/s parse). A word-at-a-time scan and a vectorisable count give 1,180 MB/s and 740 MB/s with the same output bytes, checked against a byte-at-a-time reference for every byte value at every place of a word.
2. **SigV4 signing** (`crates/blob`): four HMACs per request derive a key that depends on the day, region and service only. The key is derived once and cached (2.3 to 1.2 µs a request). The request and its signature are unchanged.
3. **Trusted fast-path documents** (withdrawn 2026-12-30: lucene-rust #1050 checks explicit documents in every build, as Java's `IndexingChain` does, and removed the trusted adds; the fast path's documents are checked like any other) (`crates/writer`, lucene-rust#665): the engine's per-document schema check is about 6% of indexing. The fast path builds its documents from fields the shard registered, as the document API does, and that API already runs the check in debug builds only. Release builds skip it for fast-path documents; debug builds run it, and a generated corpus (`crates/shard-engine/tests/it/fast_trusted.rs`) indexes thousands of documents through it in a debug build. +14% documents a second.
4. **Groups of one slice applied together** (`crates/node`, `crates/writer`): a bulk applied its shard groups one after another, and each waits for the log window its records land in (about 255 ms), so a bulk over N shards took N windows: 1 s over 4 shards, 2 s over 8, about 8 s over 32 (measured; `crates/node/tests/write_load.rs`). At the target of up to 100 shards an index, that is the dominant write latency.

## Decision

Items 1 and 2 are internal speedups with the same output. Item 3 (withdrawn 2026-12-30, see above: every document is checked now, so its gain is given up; re-measure with the checked adds before relying on that figure) skipped a check only for documents the shard itself builds: `Shard::index_routed` marks a write trusted exactly when `FastIngest::prepare` produced its documents, which is the only constructor of such documents; the complete path, replay and every other caller still validate, and debug builds validate everything. The differential test is `fast_documents_pass_the_schema_check_*` in `crates/shard-engine/tests/it/fast_trusted.rs`.

Item 4 adds `Target::dispatch`, whose default stays serial. The node's implementation applies the groups of a slice together (`crates/node/src/writer/fanout.rs`):

- **Width:** at most the limiter's free room (its limit less what is in flight), at most 33 groups at a time for a slice (its own thread and 32 more), and the added threads of all slices on a node are held to 128. A slice that finds them taken runs on fewer, down to its own thread alone; a thread that cannot start leaves its share to the others. So no input makes a request panic for want of a thread, and the thread count is bounded per node, not per request.
- **Order and answers:** one job a shard, so a shard's items stay in request order inside its group; slices stay sequential; answers come back in the order of the jobs and land at each item's position. A short answer list fails closed (the item stays unapplied).
- **Panic:** a group that panics fails the request after the other groups finish, with no ack for it.
- **Limiter:** each group is still admitted on its own and is refused with 429 rather than waited for. Width follows the limiter's room, so a bulk does not exhaust it on its own; under pressure (the limit falls to its floor of 4 when appends are slow) a bulk over more shards than the room runs the rest after the first finish, one window each, as before. Other requests' groups may still take the room first, and then a group is refused per item exactly as it was.

No setting: none of the four has a measured downside.

## Alternatives rejected

- Checking every document in release builds: costs the 6% for documents that cannot fail it.
- A setting for item 4: the serial path is only slower; keeping it would keep the defect on by default.
- A per-slice cap alone: N bulks would add N times the cap in threads; the node-wide count bounds that.
- One thread a group from a pool: the node has no write pool today, and scoped threads end with the request.

## Consequences

Bulk latency over many shards no longer scales with the shard count. Memory: grants are per slice and unchanged, but the outcomes and records of every group in a slice are live together where a serial loop freed each before the next; the peak is still bounded by the slice, and each added thread carries a stack. Requests: no new request and groups share log windows, so PUTs can only fall; no budget row asserts this for a multi-shard bulk yet. A schema check that fast-path documents would fail in release is not reachable by any input the corpus covers, and the debug assertion holds it in every test run. Each fan-out spawns short threads; a pool is the next step if the spawn cost shows in a profile.
