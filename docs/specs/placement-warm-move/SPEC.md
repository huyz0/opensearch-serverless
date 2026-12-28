# A moving shard is opened before its head changes hands

## Serves

A [hand back](../placement-hand-back/SPEC.md) pauses a busy shard's writes for 400-650 ms per move: the holder's publish, its head release and the new owner's cold open all run while the shard is quiesced. In the 30 s after a join, write p99 goes from 231-293 ms (hand back off) to 429-579 ms (on). The setting stays off until that pause is within the project's bar: write p99 within 5%, no extra S3 requests. Decision: [ADR 0108](../../adr/0108-a-moving-shard-is-opened-before-its-head-changes-hands.md), option T1.

## Change

Delivered in slices. Each slice is merged with its own criteria, behind `serverless.placement.hand_back.enabled` (off).

1. **Head transfer** (`oss-cluster`): `ShardHeadStore::transfer(index, shard, (node, ephemeral), term, uuid, (to node, to ephemeral))`. One read and one conditional swap. It applies only while the head names the caller's process at `term` for `uuid`, and writes the new owner at `term + 1` with a fresh claim, the same uuid and the same writers. A bucket member answers `None` and is given back as before.
2. **Prepare** (`oss-transport`, `oss-node`): a Rust-only action `internal:serverless/placement/prepare(index, uuid, shard, term, generation)`. A Java node refuses it as an unknown action, and the holder then moves the shard cold. Its answer carries the new owner's ephemeral id, or a refusal (no room, no memory, not a writer).
3. **Standby and adopt** (`oss-node` writer): the new owner restores the named commit into a standby keyed by (uuid, shard, generation), under a memory reservation and a per-node cap (32), and expiring when unused (30 s). The standby is of the register's commit when the prepare runs; the generation the prepare names is advisory, since the open plans against the register it reads. A commit past the bound (128 MiB, so the restore answers inside the holder's 30 s call deadline), or one that cannot be read, is prepared with no standby; only no memory refuses. The prepare itself is remembered longer (10 minutes, at most 1,024), so a hand-over whose standby expired, or whose first open failed, still opens without taking its own head. When a head names this process at the prepared term + 1 with no writers, the new owner adopts the register's generation and serves without a swap: from the standby when the manifest is the standby's generation or builds on it, fetching the added files up to a byte bound, and otherwise from the whole commit. A head at any other term, with writers or for another uuid is taken as before. The first publish after an adoption never overwrites a register that moved: it fails, and the shard is let go and reopened by a take.
4. **The move** (`oss-node` writer, `hand_back`):
   - Publish unquiesced.
   - Prepare.
   - Quiesce, and publish the delta with a register swap.
   - Transfer, then mark the slot moved and forward waiting groups.
   - If prepare is refused or the call fails, the shard does not move this pass (ADR 0108). If the peer does not know the action (a Java node) or the transfer is not possible (bucket), do today's cold move.

## Acceptance criteria

- AC-1: a transfer writes the new owner at the next term with the same uuid and writers, in one read and one swap, and the old owner can then neither release nor transfer it.
- AC-2: a transfer by a process the head does not name at that term and uuid, of a head naming a node alone, to the holder's own node, of a missing head, or that loses its swap, changes nothing; a transfer keeps the writers the head names and stamps a fresh claim. (A bucket member's `None` is the `member_of` guard, with no test until bucketed indexes are moved.)
- AC-3 (slice 2): prepare round-trips on the wire and malformed messages are refused; the new owner's answer is its ephemeral id or a refusal, and what it remembers is bounded and expires; the holder tells a prepared shard, a refusal, an unknown action and a failed call apart. (What the holder then does is AC-6.)
- AC-4 (slice 3): a standby is adopted only under the conditions above. A head at another term than the prepared term + 1, for another uuid or naming writers is taken as before; a manifest that does not build on the standby, files over the byte bound, an expired standby or none open from the whole commit with no swap, and so does an open retried after one that failed. A first publish over a register that moved fails, writes nothing, and lets the shard go.
- AC-5 (slice 3): the standby cap, the prepare cap, both expiries and the memory reservation hold, and a standby never adopted returns its memory.
- AC-6 (slice 4): writes racing a warm move land exactly once, at pipeline depths 1 and 8; a refused prepare leaves the shard where it is this pass, and a peer that does not know the action gets the cold move. The holder publishes nothing after its transfer: the slot stays quiesced from the delta publish to marked moved, and neither the publish timer nor a staged flush reaches it (a test races the timer), because the new owner's adoption fails rather than overwrite a late commit, and a write acknowledged by both in that overlap is not promised.
- AC-7 (slice 4): a warm move's request counts are rows in the request budget table (exact), with 0 LIST, and within 2 of the cold move's per shard when nothing is written while the new owner prepares; a write in that window adds the delta's publish and fetch, a row of its own. The open of a shard prepared here but not yet handed over reads its head twice (the adoption check, then the take); the rows count it.
- AC-8 (slice 4, by hand): write p99 in the 30 s after a join, against the setting off, reported as provisional (the bar is 5%).
- AC-9 (slice 4): searches keep answering across a warm move, which publishes nothing at the new owner's open. The adopted commit reaches the shard's readers as a take's first commit does. A reader whose commit the old holder staged, told by it that the shard is not its own, subscribes to the node the head names and holds its tail, rather than only asking how far its writes went. A shard handed over that no write has opened is opened by the new owner when a reader asks it; a head not handed there is never taken at a reader's ask (one head read for a shard prepared there, none for one not). A reader whose commit holds every record it was pushed is not counted as having left one out, and one that opens a newer commit asks anew for a subscription whose answer missed writes. A write that entered the old holder and reaches the shard after its hand-over goes on to the new holder.
- AC-10 (slice 5): the pause a warm move puts on a shard's writes is its head swap and the new owner's open from memory. The holder reads the head before it holds the shard's writes back, and swaps it after, in one read and one swap as before; a head that changed between the two is not swapped, and the shard is given back as before. Once the swap lands, and while the writes are still held back, the holder tells the new owner, with the head it wrote and the register generation it last wrote; the new owner opens the shard from its standby, reading the descriptor and neither the head nor the register when the standby is at that generation, and the register when it is not or the holder does not know it. A word for a shard not prepared there, or with a head that does not name that process at the prepared term plus one for that incarnation with no writers, or that does not parse, opens nothing and reads nothing, and the prepare stays. A peer that does not know the word, or a word lost, leaves the first write to open the shard as in AC-4. The word round-trips on the wire, and an empty head or a generation below -1 is refused.

## Test plan

Slice 1: `crates/cluster/tests/it/leases/heads.rs` over the emulator. Later slices: the writer's integration tests over the emulator with the real head store, and `scale_out_evidence.rs` for AC-8.

## S3 request budget

Slice 1 adds no request on any path; `transfer` is unused until slice 4. Slice 2 adds none. Slice 3, only on a prepare (none are sent until slice 4): the standby is 1 register GET and 1 ranged GET a blob of the commit, which the cold open no longer makes; a handed-over open is 1 head GET (only for a shard prepared here) and no head swap, plus the register read and 1 ranged GET a blob of the files the standby lacks. A warm move: per ADR 0108, +2 PUT for the delta publish, -2 for the transfer replacing release plus take, +1 register read. Nothing while idle, no LIST.

## Switch

The existing `serverless.placement.hand_back.enabled` (off). With it on, the warm move replaces the cold one, and the cold path stays as the fallback.

## Risks

See ADR 0108's failure cases; each is an AC above.
