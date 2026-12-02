# ADR 0108: A moving shard is opened before its head changes hands

**Status:** Accepted after independent review, 2026-12-02 (two fencing reviews; T1 only, with their changes)

## Context

[ADR 0107](0107-a-writer-hands-busy-shards-to-their-placement-owner.md) hands a busy shard to its placement owner, behind a setting that is off by default. The cost that keeps it off is the write pause while a shard moves. One measured run (debug build, emulator with the Java latency profile, 7 moves) split the pause like this:

| Phase | Time |
|---|---|
| Holder publishes what the shard owes, quiesced | 155-230 ms |
| Holder gives the head back (read and conditional swap) | 69-91 ms |
| New owner's cold open on the first forwarded write (`take.released.round_trips` = 10, sequential) | 167-396 ms |

That is 400-650 ms per moved shard. Bulks span most shards, so in the 30 s after a join, write p99 went from 231-293 ms (setting off) to 429-579 ms (setting on). The project's bar for turning a setting on by default is write p99 within 5% and no extra S3 requests.

Two independent reviews compared four options: pace the moves, a warm move, a warm move with the tail passed in memory, or stop. Both chose the warm move. This ADR records it, together with the fencing question the reviews raised.

## Decision

A move becomes four steps. Only the last two pause the shard.

1. **Publish outside the pause.** The holder publishes what the shard owes without quiescing it, so writes go on.
2. **Prepare.** The holder sends the new owner a new transport request, `prepare(index, index uuid, shard, term, commit generation)`. The new owner restores that commit into a standby, keyed by (uuid, shard, generation). A standby is an in-memory directory under a memory reservation, at most a fixed number per node, and it expires when unused. The new owner opens no engine on it, takes no head and serves nothing. Its answer carries its ephemeral id; the holder never takes it from cached leases. If the new owner refuses (no room, no memory), the shard does not move this pass.
3. **Transfer.** The holder quiesces the shard and waits for its in-flight groups. The delta is then published with a swap of the commit register, never just staged. One conditional swap on the head hands it over: owner = the new owner with the ephemeral id from its answer, term + 1, same index uuid, writers unchanged (empty after the publish). The preconditions are `release`'s (the head names this process at the term it holds, for this incarnation), and stricter in two ways: a head with no uuid, or a hand-over to the holder's own node, is refused, and the move falls back to the cold path. The swap replaces today's release plus the new owner's take, so 2 requests instead of 4. The holder then sends `transferred(index, uuid, shard, term + 1, delta generation)`, marks the slot moved, and forwards waiting groups whole, as today.
4. **Adopt.** The new owner accepts a transferred head the way it accepts a head of a shard that slept here (`still_ours`): it reads the head, with no swap and no new term. The warm path is taken only when all of these hold:
   - the head names this process (node and ephemeral id) at exactly the prepared term + 1, for the prepared uuid, with no writers;
   - the commit register's manifest was written at the prepared term by the holder, and builds on the standby's generation.
   It then fetches the files that manifest adds, which may be more than one segment after a merge, up to a byte bound. It opens the engine, adopts that exact generation in its publisher, and serves without publishing first. If its first swap then finds another generation, it fails with `AdoptionLost`; it does not re-read and overwrite. Anything else (a head taken by `acquire` instead of a transfer, a term or uuid that differs, writers named, files over the bound, no standby) drops the standby, and the shard opens cold. A head that names this process with no writers is opened from the register without a swap even with no standby, so a lost `transferred` never sends the new owner through `acquire`. That matters because `acquire` on a node's own head would name it among the writers and fence its own live log.

Serving before the new owner's first publish is what a take after a release already does when the head names no writers (`open_taken`). Fencing comes from the generation check on the commit register and the term check on publish. Until the new owner's first publish, the holder is kept off the register by order in the move (publish, then head swap, both under the quiesce), as with today's release.

**The tail.** A busy shard acknowledges writes between step 1 and the quiesce. Those writes are only in the holder's log. Two ways to carry them:

- **T1, a delta publish under the quiesce.** The holder publishes again after quiescing: the files written since step 1 and the commit swap, about 2 round trips. The new owner fetches the files the new manifest adds. No log replay, no head format change, the holder stays out of `writers`, and today's no-self-fence rule holds. Estimated pause: about 250 ms (delta publish ~100, transfer ~75, head and register reads and the delta GETs ~75). Requests per move: +2 PUT for the second publish, -2 because the transfer replaces release plus take, +1 register GET. A standby that goes stale costs a second full restore.
- **T2, the holder named in `writers`.** The transfer appends the holder to `writers`, and the new owner replays the holder's log tail with the existing unfenced reader (`NodeLogTakeover::unfenced`, which reads up to each epoch's first free slot and fences nothing). Estimated pause: about 125 ms. Today every path that names a node in `writers` names a dead or revoked node, and successors fence what they read. A live holder in `writers` would be fenced by any later successor that uses today's fenced reader, which breaks the holder's log for all its shards. T2 is safe only with a new rule that applies to every successor: fence a named writer only when its lease is revoked or expired; read a live one unfenced. A live non-owner is named only by a voluntary transfer, and it stopped writing the shard before its own swap. That rule changes takeover for every shard. It needs its own fencing review and tests against crash and partition schedules.

The first build is **T1**. T2 follows only if T1's measured pause misses the 5% bar, and only after its own review.

The setting stays `serverless.placement.hand_back.enabled`, off. With it on, the warm move replaces the cold one, and the cold open remains as the fallback for any mismatch. There is no second setting unless a measured downside of the warm move against the cold one calls for one.

## Consequences

- One new transport action. The holder writes a head that names another process; this is a release and a take folded into one swap made by the current owner.
- Memory: a standby per prepared shard, bounded by a reservation and a per-node cap, and released on expiry or adopt.
- Requests per move stay within one or two of today's (`placement.hand_back.*` rows are re-measured and stay exact). Nothing is added while idle, no LIST is added, and nothing scales with documents or time.
- Failure cases the tests pin (also: the standby cap, its expiry, the delta byte bound, a restarted new owner recovering by today's path):
  - After a prepare, the holder acknowledges more writes and crashes before the transfer. The new owner then wins the head by `acquire` (term + 1, writers = the holder). It must not serve the standby: the writers check sends it cold, and it replays the holder's log.
  - A standby whose manifest does not build on the register's (the holder merged or published again) is never served. The shard opens cold.
  - An index deleted and recreated never adopts the old incarnation's standby: the uuid is checked.
  - The transfer's answer is lost. The holder re-reads the head before it serves again. A head that names the new owner without a standby is adopted by a cold open.
  - The new owner dies after the transfer. Today's revoke-and-take recovers the shard. With T1, `writers` does not name the holder, so nothing fences a live node.
  - A group in flight at the quiesce is acknowledged exactly once: either by the holder, and in the delta publish, or forwarded.
  - A shard moved A to B and back to A works, and nothing fences A.
  - An unused standby expires, and its memory is returned.
