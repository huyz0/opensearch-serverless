# 0909: State groups sit on subsets of the state nodes, and idle groups go quiet

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0908 slice G5), 2026-12-18, after two independent design reviews, both "accept with changes" (see "Review"). Client routing (P4) was settled by a third, tie-break review.

## Context

[ADR 0908](0908-ebs-metadata-and-membership-without-the-object-store.md) moves index metadata, shard heads, commit registers and leases onto the `state` role: 20 to 40 GB of registers a cluster (estimate). Two things in the state role as built make that impossible past a few GB:

- **Every range sits on the same voters.** `members_driver.rs` makes every voter of group 1 a replica of every data group (at most 7, `MAX_VOTERS`). Each voter holds every register in memory; adding state nodes adds no capacity.
- **Idle groups never go quiet.** Every leader sends an `Append` to every follower each `heartbeat_ticks` (2 ticks of 100 ms) and every follower answers. At 400 groups of 3 that is 8,000 messages a second for no work, and every node drives a timer per group. The node drivers also poll every led group (`Query::Members` every 5 s, `Query::SplitPoint` every 10 s with split on), and every query is a ReadIndex round, so even with heartbeats stopped those polls would keep the groups awake.

What exists to build on: single-server member changes with learners and promotion ([ADR 0905](0905-the-state-group-changes-its-members-one-server-at-a-time.md)); a node starts an unknown group as a learner when its leader appends to it, if the sender is a configured peer and the root map names the group (`reconcile.rs` `Joiner`); group 1 follows the register `members/desired`; a split's child starts on its parent's voters ([ADR 0906](0906-the-state-role-splits-its-keys-into-ranges.md) R4).

## Decision

### P1. The pool: one register in group 1 lists the nodes that may hold data groups

A register `members/pool` in group 1 holds `replicas=<r>` and then `id=node[@zone]` entries, comma separated (`replicas=3,4=state-4@a,5=state-5@b,6=state-6@c,7=state-7@a`). At most 512 entries (ADR 0105's cluster bound), ids unique, names unique, `r` one of 1, 3, 5, 7 (an even count tolerates no more failures than the odd one below it), at least `r` entries, and either every entry has a zone or none has (a mix would let "no zone" stand for a real zone already used). Written only by group-1 members (the same write rule as `members/desired`, `handlers.rs` `map_write_ok`, which also refuses a value that does not parse), through `GET/PUT /_serverless/state/pool` beside `/_serverless/state/members` (same body style, Create or Swap over the generation read, `all_access`).

- **No register, no change:** data groups keep following group 1's voters exactly as today. Writing the pool is the switch, so placement needs no node setting; `r` lives in the register because it must be the same for every leader and is operational (persisted, dynamic, not env).
- An id in the pool is the node's id in every data group it joins. The admin route refuses a pool that gives a root member's id another name or a root member's name another id, and one whose groups would average more than 75% of `serverless.state.max_groups` a node (`G*r/n` with `G` the map's ranges). The same id/name check applies to `members/desired` and the platform source. The operator writes the pool; nothing writes it automatically in this ADR. Ids are never reused **within a group** (the group's `ever` set); reusing a retired id for another node in the pool is refused by the route against group 1's `removed` set and otherwise only means a group that once held that id never takes it again.
- Group 1 itself is not placed: it stays on `members/desired` (small, holds only the map and these two registers).

### P2. The target: rendezvous hashing with zones, per group

For a data group `g`, the **target** is a pure function of the pool, `r` and the group's own removed ids:

1. Candidates: pool entries whose id neither the group nor group 1 has removed (`Members::removed` of each), ranked by `mix(g, id)` descending, where `mix` is a pinned function (splitmix64 finaliser over `g ^ rotl(id, 32)`, with test vectors, never `DefaultHasher`), so every version computes the same ranking (rendezvous hashing: adding or removing a pool node moves only the groups whose top `r` it enters or leaves, about `r/n` of them).
2. Walk the ranking once taking at most one candidate per zone (an entry without a zone is its own zone) until `r` are taken; then walk again filling up to `r` with any not yet taken.

Every leader computes the same target with no extra state. A client cannot compute it exactly (it does not know the group's removed ids), see P4. Balance is statistical: with `G` groups and `n` pool nodes a node holds about `G*r/n` groups; `serverless.state.max_groups` (64) still caps a node, and a node at the cap refuses to start another group (see P3, stuck learner).

### P3. Moves: swaps, one step a pass, toward the target

When a pool exists, `members_driver::plan` aims at the target instead of group 1's voters. One step a pass, in this order:

1. Remove a learner that is not in the target, or whose matched index has not moved for 10 minutes (dead node, node at `max_groups`): it gives up on that node for this group. Because the target excludes the group's removed ids, the next candidate in the ranking takes its place, with no new state.
2. Remove a voter group 1 removed (gone for good), whatever the count.
3. If the group has more than `r` voters, remove one voter not in the target: silent ones first, the leader itself last.
4. At 7 voters with a caught-up target learner waiting, remove a voter not in the target first (the only time a group dips to `r - 1`, 6 of 7).
5. Else promote the most caught-up target learner (within 64 entries of the leader's log and heard lately; fewer than 7 voters).
6. Else add a target id the group does not hold as a learner (at most 2 learners, at most 9 members), named from the pool, skipping a node that is already a learner of another group this node leads.

No voter is removed unless the voters left keep a majority the leader heard from within the last election timeout (the leader counts itself). The leader's view comes from a new read `Query::Progress` (request tag 8, reply tag 18: last log index, and each peer's matched index and whether it answered lately), asked only when there is a step to take.

So a move is a swap: add, promote (`r+1` voters), remove (back to `r`). A 7-voter group with `r = 3` first shrinks to 3 by removing non-target voters (never below `r`), then swaps. The group never has fewer than `min(r, current voters)` voters (`r - 1` in the 7-voter swap of step 4) and never removes a voter before its replacement votes, except to come down to `r` or to drop an id group 1 removed.

**Throttle.** A node's driver makes at most one `AddLearner` a pass (5 s) across all the groups it leads, and a node catches up at most 2 joining groups at once (groups it started within the last 10 minutes that have applied nothing, not failed or removed; with or without a pool); a joiner refused for that reason is a learner without progress for a while, and the 10-minute patience is sized so a queue of such learners is not given up. Adding a pool node therefore moves its share of groups at about one a 5 s per leader node, each a snapshot install of up to 1 GiB in 2 MiB pieces.

**Splits.** The splitter skips a group with a learner (mid-move), as well as one with a split pending; a group still shedding voters down to `r` may split, and its child then moves like any group. A child starts on its parent's voters (ADR 0906 R4 unchanged) and then moves to its own target: almost every split later costs about `r` snapshot copies. A child cut does not check `max_groups`, so a split can take a node one past it.

The joining side: a node starts an unknown data group when the sender is a configured peer **or a pool member** (pool read from group 1 through the same 1 s cache as `in_map_recent`, so a flood of frames does not drive reads of group 1), the root map names the group, and the pool maps this node's own name to its own id (`serverless.state.id`); otherwise unchanged.

### P4. Clients find a placed group

**Decided by a tie-break review: a fallback order in the group client; nothing is written to the root map.** Recording members in the map (the other option) would need pool-only leaders to write group 1, which only group 1's members may (`handlers.rs`), would change the 8-byte map value whose create is a split's commit point, and would still need the fallback for an entry gone stale when a leader dies between its member change and the map write. Because a pool id is the node's id in every data group (P1), any `NotLeader(Some(id))` hint can be named through the pool, so the fallback is exact enough:

- Each group's client keeps its own learned member list (at most 9), filled from the ids its `NotLeader` hints name, named through the pool; a learned member that cannot be reached is dropped, and the list is cleared when the pool changes. The shared roster (group 1's members) stays the last fallback. (As built: hints only, no `Query::Members` read, which would cost a call on the hot path.)
- The leader is cached by id, not by position in a list.
- Candidates in order: the cached leader, the learned members, the group's pool ranking (its target, then the next in its ranking, `r + 2` in all; the rest of the pool is not asked), then the roster, within the client's hop limit (12). The pool is read on a client's first use, when a hint names an id the client does not know, and after a call that found no member, at most once a second and without holding a lock across the read.
- A split's child is narrowed to its replicas named through the pool as well as the roster.

A stale candidate costs a hop, never a wrong answer (Raft and the range bounds decide). Without a pool nothing changes.

### P5. Quiescing: an idle group stops its heartbeats and timers

A Raft option `quiesce_ticks` (node setting `serverless.state.quiesce_ticks`, read at start like `election_ticks`; 0 = never, the default; see "Default" below). Group 1 never quiesces (the drivers read it every few seconds).

**Leader quiesces** after `quiesce_ticks` ticks in which, every tick: commit equals its last index, is of its own term and is applied; no proposal, read or parked read is pending; no member change is uncommitted, `farewell` is empty, no snapshot is being sent, no split is pending; everything persisted is synced. It then sends one probe round (a heartbeat with a fresh `ctx`) and waits up to an election timeout for every peer to answer it; it quiesces once every peer that answered holds its last index and those peers with itself are a quorum of voters. A peer that did not answer (dead, or a learner that never started) does not keep the group awake; when it comes back and its timer runs out, its pre-vote wakes the leader (answers never wake anyone). It sends `Msg::Quiesce { term, index }` to each active peer and stops: no heartbeats, no CheckQuorum.

**A follower or learner quiesces** on `Quiesce` from its current leader in its current term when its last index, commit and applied index all equal `index` and everything it persisted is synced (no gated message waits); otherwise it ignores it and stays awake (its timer then runs out and its pre-vote wakes the leader: the lazy path, never a safety issue).

**Wake:** a message that passes `recv`'s filters (not from a removed id, not of a stale term), a proposal or a read wakes a quiesced replica. `Tick`, `Synced` and `Installed` do not. A woken leader resets CheckQuorum (`elapsed = 0`, `active = {self}`) and heartbeats at once. A follower woken by a `PreVote` or `Vote` wakes with only two heartbeats left of its lease: a live leader, woken by the same campaign, is heard within them and the campaign fails (so a restarted follower or a lost `Quiesce` changes no leader); a dead one is replaced after about one election timeout. Woken by anything else it keeps `leader` and restarts its timer. A client call to a quiesced follower wakes it and is answered `NotLeader(leader)`; the client then calls the leader, which wakes on the call. With the leader dead, the woken follower's timer runs out after one election timeout, its pre-vote wakes the others already out of lease, and it is elected: one to two election timeouts (1 to 2 s at defaults) after the first call, within the client's 5 s deadline.

**Safety** does not depend on timers: Raft's election and commit rules are unchanged, and reads are ReadIndex only (no lease reads, ADR 0902), so a quiesced leader deposed while asleep cannot answer a read or commit a write without a quorum round in its term. A quiet leader runs no CheckQuorum, so one partitioned while asleep still reports itself leader until something wakes it; nothing decides on that report alone.

**Liveness cost:** a quiet follower whose leader's node leaves the fleet view (its lease is gone) wakes within a second and campaigns with two heartbeats of its timeout left (G5d). A quiet group still does not notice a leader wedged on a node that keeps its lease (a stuck driver, a hung fsync), and a quiet leader runs no CheckQuorum, so a lost follower is not re-replicated until something touches the group; a second loss before then can lose its quorum.

**Default (decided 2026-12-18, two independent reviews):** measured on an in-process three-node cluster over the real transport with 400 idle data groups x 3 replicas, default clocks, 10 s window (provisional, `crates/node/src/state_role/tests/idle.rs`): release build, off 1.81 CPU cores and 8,006 replica messages/s for the three nodes, on (30 ticks) 0.33 cores and 0 messages/s; debug build 3.69 vs 0.39 cores. Both reviews: turn it on once the liveness gaps are closed, not before; the default stays 0 in G5d. Conditions for the flip (a later slice): a wedged leader on a live node becomes "gone" (a node watchdog that gives up its lease or marks itself unhealthy when a driver or WAL sync stalls past an election timeout, with a planted-fault test); a follower lost from a quiet group is re-replicated (the member driver plans from the fleet view, not only the last reported configuration); a quiet follower that knows its leader by no name still wakes (`ReplicaOutbound::present` answers yes for an unknown name); crash failover with no calls measured on and off; first-write latency and churn under writes every 1-5 s measured (write p99 within 5% of off); the whole gate run with the default flipped, tests that assume groups never quiet pinned to 0. The value: one review 30 ticks (the measured value), one 50 (5 s, room for bursty writers); chosen with the churn measurement.

**The driver sleeps.** The core exposes `quiet()`; while quiet and with no call pending, the service's driver thread waits on its condvar for a message or a call, looking up once a second for a stop (instead of every tick), so a quiet group costs one thread wake-up a second. `Status` reports `quiet`.

**Node drivers stop polling idle groups.** The member driver plans a quiet group from the configuration its replica last reported (`Action::Members`, kept by the service) and acts only if the plan has a step. Until learner give-up lands (G5b), a learner that never catches up makes that step a refused promotion every pass, so such a group does not stay quiet. The splitter skips a group whose applied index has not moved since it last found the group too small to split (not merely a quiet one: a write that crossed the threshold and was followed by quiescing must still be seen). Any other periodic query on a data group uses the same test.

### P6. Costs and bounds

| | Today | With P1 to P5 |
|---|---|---|
| Registers in memory a state node | all of them, on each of 3 to 7 voters | about `r/n` of them (`n` pool nodes), capped by `max_groups` x 1 GiB |
| Idle-group messages | 2 x followers / heartbeat a group: 8,000/s at 400 groups of 3 (arithmetic, to be measured in G5d) | 0 for quiet data groups; group 1 as today |
| Idle-group CPU | a timer and a heartbeat round a group | a tick that returns at once |
| Move of a group | none | one learner catch-up (a snapshot install of the group, up to 1 GiB, over the transport, in 2 MiB pieces) per moved replica; rendezvous moves about `r/n` of the groups when one pool node is added or removed; changing `r` moves nearly every group; a split costs about `r` copies as its child moves; throttled to one add a pass per leader node and 2 incoming catch-ups a node |
| S3 requests | 0 | 0 |

### P7. What the backup round needs

The backup (ADR 0910) runs on group 1's leader and exports the groups it holds. For each group the root map names that it does not hold (no running replica, or one failed or removed), it sends `internal:serverless/state/backup` to the group's likely holders (pool places, then roster) with the index and key of the group's entry in the last set and a fingerprint of the backup target. A node answers at once: not held, not the leader, another target, busy, or working; a group's leader hands the ask to one of two export workers (queue 64, one export per group) that export the snapshot (node-local, no Raft step, so a quiet group stays quiet), refuse when behind the last set's index, answer `Unchanged` with the group's bounds when the key is the last set's, and otherwise upload the file (create-if-absent under its content key) and answer the entry with the bounds. The root asks again each second; a finished answer is kept until told once, then for half a backup interval, so asks cannot force snapshots or uploads faster. Only signed senders among group 1's voters are answered. The root reads the map from its own export first and exports itself again last; a group the map gains in between is a gap and the round is tried again; a remote failure, a group no holder leads after 30 passes, or no answer within 600 s makes the round Retry naming the group. An unchanged round costs one call per remote group and no object-store request. Every state node needs the same `serverless.state.backup.*` settings (a node without them answers "another target"; a directory target needs a path every state node shares). A holder answers a failed, removed or stopping replica as not held, turns a panicking export into a failure, drops queued asks when it stops, and keeps an answer nobody came back for 600 s; a failure on one holder sends the root to the next; with remote exports the root exports locally only the groups it leads, and a stopping backup ends a round that waits on remote exports. An upload made by a group's leader in a round that then fails is at most one orphan per group at a key the next round reuses (ADR 0910).

Decided by two independent reviews (2026-12-18), both choosing this shape over per-group schedules with pointers (one GET per group per round, and ADR 0910 rejected independent schedules) and over the root pulling bytes (every byte twice, the root a bottleneck). One review also asked for bounds in the set's entries so a group that cannot be reached reuses its last entry; the other kept that out of the first slice (an age bound needs its own decision): not built.

## Slices

- **G5a.** Quiescing in the Raft core (default off), `Msg::Quiesce` on the wire, the setting, sim workload with planted faults (quiesce with a lagging follower; a follower that ignores a wake) caught by liveness checks, the driver sleeping while quiet, node drivers skipping unchanged groups.
- **G5b.** The pool register, its parser and write rule, the admin route, rendezvous target with zones, the swap planner with learner give-up and the throttle, the joiner accepting pool senders, the splitter skipping groups mid-move.
- **G5c.** Clients over the pool (P4); a real-transport test with 5 state nodes, `r=3`, several ranges, no node holding every group, a pool change moving groups with no lost key.
- **G5d.** Wake on leader loss from the fleet view; measure idle CPU and messages at 400 groups with and without quiescing, then decide the default; export by a group's leader for the backup round.

## Alternatives

- **Placement chosen at split time only** (pick the child's replicas): ADR 0906 R4 cuts the child locally on the parent's voters, so the child cannot start elsewhere without a network seed that 0906 rejected; and groups would never rebalance when nodes are added.
- **A placement register per group, written by a balancer:** exact balance and pinning, but one more writer to elect and fence, and every client needs the register. Rendezvous gives each leader and client the same answer from one small register; a balancer can be layered on later by overriding the target per group.
- **Pool from group 1's own configuration (learners):** capped at 9 members; group 1 would replicate its log to every state node.
- **Quiescing by lengthening heartbeats for idle groups:** still `O(groups)` messages and timers, and lengthens failure detection for every idle group anyway.
- **Coalesced node-to-node heartbeats** (one message per node pair carrying every group's heartbeat): keeps failure detection on idle groups but still costs work per group per beat and a new batching path; quiescing removes the work instead, and G5d gets failure detection back from the fleet view that already exists.

## Review

Two independent reviews (2026-12-18), each briefed with the draft and the code, both **accept with changes**; they agreed on every point below except client routing. Changes taken: the planner deadlocked at 7 voters (promotion needs fewer than 7, removal waited for every target voter), so moves are swaps with removal down to `r` first; a learner that makes no progress is given up so a dead or full node blocks nothing; the target also excludes ids group 1 removed; a throttle on adds and catch-ups; `r` limited to odd values, pool size and zone checks, a `max_groups` check on the route, a pinned hash; quiescing off by default until wake-on-leader-loss (G5d) exists, since a leaderless idle group is a measured-in-kind downside; wake only on messages that pass `recv`'s filters and never on `Synced`/`Installed`; quiesce only when synced; the "heartbeat acknowledged after commit" condition made checkable by a probe round with a fresh `ctx`; only `active` peers counted; woken-by-pre-vote replicas wake out of lease so recovery takes one timeout, not two; the driver sleeps while quiet; the splitter skips groups whose applied index did not move, not quiet ones, and groups mid-move; a pool-only node checks the pool maps its own name to its id. Routing split between (a) a fallback order and (b) member names in the root map; a third review, briefed with both, picked (a) with the conditions in P4: (b) needs root writes from pool-only leaders, touches the split commit point's value format, and still needs (a) for stale entries.

