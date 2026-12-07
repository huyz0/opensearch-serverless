# Copy confirmations and publish-after-copies

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 2 (part 1 is [ebs-holdings](../ebs-holdings/SPEC.md)): "a commit is published only when it is safe" and "a holder records before it counts". It meets the obligations the holdings spec puts on part 2. Built in sub-parts, each pushed on its own:

- **2a** (done): the wire messages of the confirm action, and the pure rules: which nodes a writer asks and when the confirmations it holds are enough.
- **2b**: the holder's handler (2b-i, this change, the handler over a copier seam; 2b-ii, the copier over local copies and the boot wiring): copy the files, fsynced, record the shard in holdings (group commit), then confirm while it owns its record and its lease is self-valid.
- **2c**: the writer's gate before each commit-register swap (`publish_once`, `flush_staged`), behind the EBS-mode switch, off by default.
- **2d**: a restarted process reconciles its holdings record with its disk before it confirms anything.

## Change

Sub-part 2a:

- `oss_transport::actions::copy_confirm`: action `internal:serverless/copy/confirm`. Only Rust nodes speak it; a Java node answers with an unknown-action refusal.
  - `CopyConfirmRequest { parent, index_uuid, shard, term, generation, flags, files }`: the shard (`index_uuid`, at most 64 bytes, and number) and the commit (its term and the register generation it is published over) whose files the writer asks the holder to copy, each file as `CopyFile { key, offset, len }`, an extent of a blob, its key at most 1024 bytes. `flags` is reserved: none is defined and a set bit is refused, so a later meaning (a decommission pin, part 3) fails loudly on an older node instead of being ignored. At most `MAX_CONFIRM_FILES` (256) files and `MAX_CONFIRM_BYTES` (60 KiB by `file_bytes`) a request, so a request fits the 64 KiB a peer call carries; `split_files` cuts a commit's files into requests in order.
  - `CopyConfirmResponse::Confirmed { ephemeral_id }`: the files are on the holder's disk, fsynced, and the shard is in its holdings record; the process that confirmed, so the writer counts it only while that process's lease is live. The holder's zone is read from its lease, never from the answer.
  - `CopyConfirmResponse::Refused(reason)`: `Draining`, `NotOwned` (the holdings record is another process's), `NotValid` (its lease is not self-valid), `Busy` (ask again later), `CopyFailed`, `Off` (EBS mode off), `NoRoom` (disk past its watermark: ask another node). An answer that does not read, an unknown reason included, counts for nothing.
- `oss_cluster::copies`:
  - `CopyRule { min_copies, min_zones }`, default 2 and 2; `min_copies` 1 to 8, `min_zones` 1 to `min_copies`. `max_asked()` = max(`min_copies - 1`, `min_zones`).
  - `enough(rule, writer, confirmed, members, now_millis) -> bool`: the writer counts as one copy whatever its own lease says (the commit register's compare-and-swap fences a deposed writer); a confirmed holder counts once, only when `members` holds a lease for its node naming the same ephemeral id, not revoked and not expired at `now_millis` (no skew margin), and not the writer's; zones are the distinct known zones of the writer and the counted holders' leases. Enough when copies ≥ `min_copies` and zones ≥ `min_zones`. The caller passes one entry a holder, built only once that holder confirmed every request of the commit with one ephemeral id (2c).
  - `holders_to_ask(rule, writer, ranked, excluded, members, now_millis) -> Vec<&str>`: over the whole placement ranking of the shard (not cut at the reader count), skipping the writer, `excluded` (nodes that refused or failed this commit) and nodes with no live lease: first, while the writer and the picks span fewer than `min_zones` known zones, the first node of each zone not yet spanned; then, in ranking order, nodes until there are `min_copies - 1`. So it asks max(`min_copies - 1`, zones still to span) nodes, never more than `max_asked()`; a fleet that cannot cover the rule yields the nodes it has, and `enough` stays false. A refusal or failure is retried by asking again with that node excluded.

What does not change: nothing calls them yet; no request is made by any existing path.

Sub-part 2b-i, `oss_node::copy_confirm` (reader feature):

- `CopyFiles::copy(shard, files)`: the seam that copies a request's extents to this node's disk, fsynced, so that they are kept while the shard is held; `CopyFailure::{NoRoom, Busy, Failed}`. 2b-ii implements it over the local copies.
- `HolderState { draining, self_valid }`: whether this node is draining (part 3) and whether its lease is self-valid now.
- `GroupRecord::add(shard) -> Ok(owned)`: records a shard in this node's `Holdings` with the names other confirmations record at the same time, then reads the owner register once for the batch: the first caller writes a batch, the callers who arrive while it writes queue and the first of them writes the next batch with all of them, and every caller gets its own batch's result. A name the record cannot hold is refused alone, before it joins a batch. A name already recorded costs no write (the record's cache) but still joins a batch for its owner read, which starts after the write. The leader files its batch's result when it returns or unwinds (a panic files a store error), so no caller waits for a leader that is gone.
- `Holder::confirm(request)`: in order, refuses `CopyFailed` a shard name `<index_uuid>/<shard>` the record cannot hold or an empty uuid or one with `/` (no node could confirm it, so the writer asks no one again); refuses `Draining` or `NotValid`; copies every file (`NoRoom`, `Busy`, `CopyFailed` on failure); records the shard and reads ownership (`NotOwned` when fenced or no longer owned, so a recorded name another process has since claimed or cleared is not confirmed; `NoRoom` for a chunk at its bound or one that does not decode, which asking again does not clear; `Busy` for a store error, after which the shard may or may not be recorded); checks `Draining` and `NotValid` again; and only then answers `Confirmed { ephemeral_id }` with the ephemeral id its record was claimed for. A holder refused after its copy keeps the files and the record: holding more than confirmed is safe, since repair and drain read holdings as "may hold".
- `ConfirmHandler`: the transport handler of `internal:serverless/copy/confirm`; with no holder (EBS mode off) every request is refused `Off`; a request that does not decode is a `BAD_REQUEST` error.

Design of sub-part 2b-ii (decided 2026-12-07 after two independent reviews and a tie-break; built in 2b-ii-a to 2b-ii-d):

- **Pins outlive the next commit until its publish is proved.** A holder keeps, per held shard, the set of extents of its current commit key `cur = (term, generation)` and of the one before, `prev`. A request at the same key adds to `cur` (later parts, retries). A request of the same term over a higher generation proves `cur`'s commit was published (a writer asks over a higher generation only after its own swap), so `prev` is dropped, `cur` becomes `prev`, and the request starts the new `cur`. A request of a higher term (a new writer) drops nothing: the old sets are frozen until that term's first proved publish. A request of a lower term, or of the same term over a lower generation, is refused `Stale` before any copy. Replacing the set when a new list arrives was rejected by both reviews: a merge commit that then fails to publish would have deleted the published commit's files.
- **Chained increments, not writer guesses.** `flags` bit 0 is WHOLE: the files are (part of) the commit's whole list. Otherwise the request carries `base`, the key of the commit it adds to, and is accepted only when `base` is this holder's `cur` in this process; else it is refused `NeedWhole` and the writer resends the whole list. So a holder skipped for a commit, restarted or new is never left with a silent gap. The writer sends WHOLE after a commit that drops files.
- **Pins are first-class entries of the local copies' named set**, named before the copy starts (so a reader's let-go or the background worker's settle cannot delete a file being confirmed), never chosen by eviction or cut by the named bound (a pin that does not fit is `NoRoom`), and checked again after the copy. Held and reader copies share one disk budget, with pins capped at a share of it (a setting); pins may evict reader-only extents, never the reverse. One copy of an extent is in flight at a time across the background worker and holder copies.
- **Pins survive restart:** each accepted transition is written to a local pin file, fsynced before the record and the answer, and replayed at start before any eviction. A shard recorded in holdings with no pin file is "may hold": its writer gets `NeedWhole`.
- **Copies run on their own transport lane** (two reviews of three: inline on the 8 shared workers caps a node near 40 confirms a second and turns a burst into Busy refusals that re-copy elsewhere): the transport server maps an action to its own fixed pool and bounded queue, a full queue answers the existing overload rejection, and handlers stay synchronous. The holder's copier has its own rate pace, separate from the background reader copies, fetches a request's files in parallel under a global cap, and its source is a plain blob store, never a transport-backed one from inside the handler. Batching several shards' confirms into one request per (writer, holder) a tick is the expected next saving, measured before it is built.
- **Cost:** in the hybrid mode a holder that is not a reader adds GETs for each new extent it copies; 2c prefers holders that are readers.

Obligations on later sub-parts:

- 2b: a confirmation means the holder holds every file the commit references, fsynced, not only the files of this request: the writer sends a holder new to the shard (or to this writer's term) the commit's whole file list, and the manifest bytes ride with the commit as part 2c's spec decides. A holder records the shard in holdings (group commit) before it answers, and answers only while `owned()` and its lease is self-valid.
- 2c: a holder counts for a commit only when every request of the commit was answered `Confirmed` with one ephemeral id; a confirmation whose ephemeral id the writer's view does not know yet refreshes the view or asks a substitute; a single-zone fleet must set `min_zones` 1, and otherwise publishing is refused with a counted refusal, never done unsafely.

## Acceptance criteria

Sub-part 2a; later sub-parts add theirs here.

- AC-1: a request and each answer round-trip; `split_files` keeps the files in order and each request it makes fits 64 KiB even with 1024-byte keys; a request of more than 256 files, a uuid or key past its bound (written or read), a shard past 32 bits, a set flag, a negative count, a number past `i64::MAX`, an unknown reason or outcome, and trailing bytes are refused.
- AC-2: `enough` counts the writer and each live confirmed holder once: a duplicate confirmation, a holder whose lease names another ephemeral id, a revoked or expired lease, a node with no lease, and the writer's own confirmation add nothing.
- AC-3: `enough` needs `min_zones` distinct known zones: two copies in one zone are not enough at the default rule; an unknown zone counts for no zone; the zone of a stale or expired holder does not count; at `min_zones` 1 two copies in one zone are enough.
- AC-4: `holders_to_ask` covers the missing zones first, then follows the ranking; it skips the writer, excluded nodes and nodes with no live lease (absent, revoked, expired); for every rule up to 6 copies and every rotation of a test fleet it never asks more than `max_asked()`, and the nodes it asks meet the rule whenever the whole fleet does.
- AC-5: `CopyRule::new` refuses `min_copies` 0 or past 8 and `min_zones` 0 or past `min_copies`.
- AC-6: a holder confirms with its own ephemeral id only after every file of the request is copied and then the shard is recorded; confirming a shard already recorded makes no state write.
- AC-7: a draining holder, one whose lease is not self-valid, and one whose copy fails (no room, busy, failed) is refused with the matching reason and records nothing; draining or losing self-validity during the copy is refused after the record.
- AC-8: a holder whose record another process has claimed or cleared is refused `NotOwned`, also for a shard its cache already holds.
- AC-9: adds that arrive while one is written share one write of their chunk and one owner read, each caller gets its own batch's result (a batch's error reaches its callers only), a bad name is refused alone without waiting or failing the batch, a leader that panics strands no caller, and nothing is left behind once all return.
- AC-11: a shard name the record cannot hold, an empty uuid and a uuid with `/` are refused `CopyFailed` before any copy, and nothing is recorded.
- AC-12: a failed record write and a failed owner read after the write are refused `Busy`; a chunk that does not decode is refused `NoRoom`.
- AC-10: the handler answers a holder's verdict, `Off` with no holder, and a `BAD_REQUEST` error to a request that does not decode.

## Test plan

- AC-1: unit tests in `crates/transport/src/actions/copy_confirm.rs`.
- AC-2 to AC-5: `crates/cluster/tests/copies.rs` over hand-built leases.
- AC-6 to AC-12: unit tests in `crates/node/src/copy_confirm/tests.rs` and `tests/batch.rs` over a fake copier and a `MemState` that counts swaps and owner reads and can hold, fail or panic a swap and fail owner reads.

## Cost

None in 2a: pure functions and codecs. For the whole part: per publish, one confirm call a request (usually one) to each asked holder (`max_asked()` holders at most: one at the default rule when the ranking has a node in another zone), transport only, no S3 request, plus each holder's copy of the commit's new extents, which in the hybrid mode are GETs the holder would make on its first search open anyway; one holdings swap a holder per chunk touched per batch of shards it newly holds (placement rate), plus one owner-register read a holder per batch of confirmations, a state-store read (the state role in EBS mode), never a LIST. A batch holds at most the confirmations in flight on the holder at once, so at publish rates the owner reads are about one a confirmation call: per publish, `max_asked()` reads at most. 2d may drop it once a process can take over its node's record only after the old process's lease has lapsed, when self-validity alone fences. Publish latency grows by the slowest asked holder's copy and fsync; 2c measures it.

## Switch

2c gates on the EBS-mode switch, off by default; nothing in 2a runs without it.

## Risks

- **A single-zone fleet** never meets the default rule: it must set `min_zones` 1, and 2c refuses to publish rather than publish unsafely, with a counted refusal.
- **256 files a request** means several calls for a large merged commit; extents of one blob are many files only for packed blobs, and most commits name few new blobs.
- **Batches are as wide as the confirmations in flight**, which the transport workers bound (8 by default): with 1,024 chunks a batch of 8 new shards usually touches 8 chunks, so a refill after a zone loss still costs about one chunk swap per shard newly held. 2b-ii runs copies on their own bounded pool (answering `Busy` past it, so a burst cannot starve other actions on the transport workers) and gathers records past that bound, so a refill batches by chunk.
- **One failing chunk fails its whole batch**: every caller in it is refused and asks again (or another node, for `NoRoom`).
- **The rule trusts the holder's word** that it fsynced and recorded; the holder is our own binary, authenticated by the transport MAC.
