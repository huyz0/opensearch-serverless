# Copy confirmations and publish-after-copies

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 2 (part 1 is [ebs-holdings](../ebs-holdings/SPEC.md)): "a commit is published only when it is safe" and "a holder records before it counts". It meets the obligations the holdings spec puts on part 2. Built in sub-parts, each pushed on its own:

- **2a** (this change): the wire messages of the confirm action, and the pure rules: which nodes a writer asks and when the confirmations it holds are enough.
- **2b**: the holder's handler: copy the files, fsynced, record the shard in holdings (group commit), then confirm while it owns its record and its lease is self-valid.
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

## Test plan

- AC-1: unit tests in `crates/transport/src/actions/copy_confirm.rs`.
- AC-2 to AC-5: `crates/cluster/tests/copies.rs` over hand-built leases.

## Cost

None in 2a: pure functions and codecs. For the whole part: per publish, one confirm call a request (usually one) to each asked holder (`max_asked()` holders at most: one at the default rule when the ranking has a node in another zone), transport only, no S3 request, plus each holder's copy of the commit's new extents, which in the hybrid mode are GETs the holder would make on its first search open anyway; one holdings swap a holder per batch of shards it newly holds (placement rate). Publish latency grows by the slowest asked holder's copy and fsync; 2c measures it.

## Switch

2c gates on the EBS-mode switch, off by default; nothing in 2a runs without it.

## Risks

- **A single-zone fleet** never meets the default rule: it must set `min_zones` 1, and 2c refuses to publish rather than publish unsafely, with a counted refusal.
- **256 files a request** means several calls for a large merged commit; extents of one blob are many files only for packed blobs, and most commits name few new blobs.
- **The rule trusts the holder's word** that it fsynced and recorded; the holder is our own binary, authenticated by the transport MAC.
