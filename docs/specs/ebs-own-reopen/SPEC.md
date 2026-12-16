# Reopening an ebs shard from this process's own quorum log

Status: decided 2026-12-16 after two design reviews and a tie-break (see Decision); not built.

## Problem

Measured (docs/specs/zone-loss-takeover Z30, `crates/node/tests/ebs_outage_measure.rs`, provisional): after a 35 s object store outage under an `ebs` index, writes and refreshes did not come back in 3 of 4 runs, heartbeat off and on alike. The chain:

1. The store outage outlasts some peers' leases (renewals fail for 35 s, leases last 60 s from their last renewal). After the store returns, the writer's view keeps those expired copies until its next refresh (up to a refresh period, 20 s).
2. The writer's next quorum append fails (`quorum log peer call failed: no live lease`).
3. The engine already holds the group the log refused, so the writer lets go of the shard (`writer/pipelined.rs`, "the engine holds writes the log does not: the shard reopens from the log").
4. The reopen is refused for good: `writer/opener/ebs.rs` `acquire_ebs` answers `NO_EBS_TAKEOVER` for a shard with entries in this process's own live quorum log ("replaying this process's own live log is not built yet", docs/specs/ebs-quorum-takeover D4, reader side). Only a restart clears it.

So any failed quorum append on an `ebs` shard (a peer timeout, a stale view, an unknown-outcome streak) wedges that shard until the process restarts. The store outage is one way to reach it.

## Options

- **A. Read the own live epoch on reopen.** The opener reads the shard's entries from this process's own replica unsealed (`QuorumReplica::read_live`, already used to catch a peer up, `log/quorum/plan.rs`), from the published commit's position, and replays them into the reopened engine, as a takeover replays a sealed predecessor's. The live epoch keeps being written; nothing is sealed (D4 holds). Question: entries the own copy holds that no peer acknowledged (the refused group) are replayed too, though the client was refused: they may or may not be acknowledged later by a peer catch-up.
- **B. End the epoch on a refused append, then reopen as a successor of itself.** The committer ends the live epoch when a group's append is refused (as a roll does), the next open starts a new epoch, and this process seals its own ended epoch (allowed: D4 as built seals own ended epochs). The reopen then replays the shard from the sealed epoch(s) through the existing takeover path, with this node as a named predecessor. Cost: an epoch change (2 register reads, a write and a seal round) per refused append; an outage then makes many epochs.
- **C. Never let go on a refused append.** Undo the group in the engine instead. Not available: the engine has no undo of an applied group.

Separately, in any option: (D) refresh the membership view at the next lease tick after a failed refresh, not a period later, so a view gone stale in an outage recovers in one tick (5 s) once the store answers.

## Decision

**B-prime, roll on reopen** (reviews: one for A, one for B-prime, tie-break B-prime). When an `ebs` shard with tracked runs in this process's live epoch must reopen, the opener asks the log to end that epoch as a roll (no open backoff, at a safe point under the committer lock as `end_idle`/`end_degraded` do, then `close_ended`), and reopens once every epoch holding the shard's runs is closed in the register, through the existing path: `heads.acquire` at a new term, then the quorum reader over this process's closed epochs. Nothing live is sealed (D4).

Deciding reason (tie-break, checked in `close.rs`/`close/recover.rs`): a close may count a seal quorum of the two peers without the own copy and sets `L` to the highest entry they hold, so an entry only the own copy holds (a refused group no later append carried to a peer) is dropped whenever the epoch ends before a later append lands, as in the outage (the unknown streak ends it). A would have replayed that entry into a live engine while the log loses it, and later writes logged above it leave a successor's replay with a gap. Today a refused group's engine is always thrown away, so this cannot happen; B-prime rebuilds the engine from the closed log up to `L` by construction. Also against A: after the streak the runs sit in ended, unclosed epochs it does not cover. Against plain B (end on each refusal): `end()` backs off opens (1 s doubling to 60 s), failing every `ebs` shard on the node, and one epoch a refusal wears the 64-epoch register.

Must handle: end only at a safe point (no window flushing or queued, `current == Some(epoch)`; else roll after the next landed append, or refuse and retry); a roll, not `end()` (`next_open` none, no backoff), checked against `ROLL_BOUND` (refuse and retry at it), rate-limited and counted, one epoch a reopen; an epoch already ended is only closed; a close that fails (no seal quorum) refuses with a retryable error, the head unchanged; the reader reads this process's closed epochs up to the register's `L` and claims only the open live epoch (`with_own`); the open gate becomes "no tracked run of the shard in an epoch not closed", after dropping runs above `L` as `take_closed` does (fed from `close_ended` too); reopen only once the pipe drained and released; the trim stays below unpublished runs until the shard publishes; refused entries at or below `L` are replayed (an unknown outcome, as a successor does today; the refusal message says the outcome is unknown, not "could not be made durable").

D (all three reviews): the failed refresh is already retried at the next tick; the gap is a refresh that succeeds stale. Built as a one-shot: a quorum peer call failing with "no live lease" asks for a membership refresh at the next lease tick, at most one a tick (no reads otherwise).

## Acceptance criteria

- AC-1: an `ebs` shard whose quorum append was refused reopens on its writer at the next write once the quorum log acks again, with every write acknowledged before the refusal present and none lost (booted, in-process fleet).
- AC-2: booted, provisional: after a 35 s and a 50 s store outage, writes to an `ebs` index come back within a bound recorded in RESULTS.md, heartbeat off and on.
- AC-3: an entry only the own copy held, cut by a close whose seal quorum was the two peers, is absent after the reopen, and an unknown entry that reached a peer is present; the reopened shard's documents equal what a successor on another node replays.
- AC-4: the reopen's roll sets no open backoff: another `ebs` shard writing on the node throughout gets no refusal; at the roll bound the reopen refuses and is retried.
- AC-5: a reopen never seals the epoch being written; a successor on another node racing it leaves one head holder and no acknowledged write lost.
- AC-6: after a quorum peer call fails with "no live lease", the membership refreshes at the next lease tick, at most once a tick; no failure, no extra read.
