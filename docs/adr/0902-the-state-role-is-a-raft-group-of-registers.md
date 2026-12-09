# 0902: The state role is a Raft group of registers, hand-written sans-IO and held to a simulation

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900, slice 4), 2026-12-09, after two independent design reviews, briefed with the requirements and not with this text. They agreed on every question below, so no tie-break was needed. The owner decides when the branch moves to `main`.

## Context

ADR 0900 section 3 fixes the shape of the built-in `state` role: per-key linearizable registers on an ordered-range multi-Raft, ReadIndex reads, generations stored with keys, so that every existing single-key CAS protocol runs unchanged. It names openraft as "the candidate" and says slice 4's own ADR comes first. This is that ADR, for the first build: **one group**. Ranges, split and move are slice 6.

What the group must be: a `StateStore` backend (the seam of slice 1, [state-store](../specs/state-store/SPEC.md)) whose registers survive the loss of one AZ, with no object store and no FoundationDB, on dedicated state nodes or on ordinary ones. It carries the catalog (descriptors, names, aliases, shard heads, commit registers, leases), so it is the largest correctness risk of the EBS mode: a stale read or a lost acked write is a split brain on a shard head.

## Decision

### S1. The Raft core is hand-written, sans-IO, in a crate of its own

`oss-state` holds `Raft::step(Input) -> Vec<Action>`: a pure state machine. Time is `Input::Tick`, the network is `Input::Recv` and `Action::Send`, the disk is `Action::Persist` answered, in order, by `Input::Synced`, and client requests are `Input::Propose` and `Input::Read`. The core reads no clock, opens no file, spawns no thread and draws its only chance (election jitter) from a seeded generator.

Rejected: **openraft** (async, tokio-bound, its own timers and storage traits). Virtual time, fault injection and bit-for-bit replay would need a runtime simulator patched underneath it; it adds a large, churning dependency to a repository that pins exact versions; and the `StateStore` trait is synchronous, so an async core adds a bridge for nothing. **tikv/raft-rs** is the realistic fallback: it is sans-IO too. We switch to it if simulation sweeps keep finding core bugs after the first weeks. The risk of a hand-written Raft is real and is bounded by S6, which we need whichever core we use.

The core has pre-vote, CheckQuorum and leader stickiness (a replica that heard a leader within one election timeout ignores vote and pre-vote requests), a no-op entry on election, ReadIndex, and static membership of 1, 3 or 5 voters.

### S2. A replicated change is deterministic; the leader draws the random

A log entry holds an `Op`: `Create`, `Swap`, `Delete` or `Noop`. Applying it is a pure function of the registers and the entry. The first generation of a register is random (ADR 0007: so a stale swap cannot land on a re-created register), and a draw inside `apply` would differ on each replica. So the proposing host supplies `rand` and it travels in the entry; `oss_blob::register::bump_generation(generation, rand)` is the one place that turns it into a generation. A register's generation is stored with its key in the state machine, never taken from a log index, so it survives snapshots, splits and moves unchanged (ADR 0900).

### S3. Reads are ReadIndex, from the leader, after the leader's own term has a committed entry

A read waits until (a) the leader has committed an entry of its own term (the no-op), (b) a quorum has answered a heartbeat sent after the read arrived, and (c) its commit index at arrival is applied; then it answers from the registers. A read that arrives before (a) parks. A replica that is not the leader answers `NotLeader(hint)`. **Lease reads are not built**: they need a stated clock-drift bound and a simulation of skew that can break it, and a group this small gains little. Follower reads are a later change.

### S4. Replies are definite or ambiguous, and the ADR 0007 contract stands

`NotLeader`, `Busy` and `Refused` mean nothing was proposed: retry freely. `Ambiguous` means the write was proposed and leadership was lost before its fate was known: it may apply later, or never. A timeout is ambiguous too. Callers already re-read after an ambiguous `Err`, and every existing protocol is idempotent against generations. **No exactly-once layer (client id and sequence) is added:** it needs a replicated session table with expiry that must survive snapshots, and it still cannot promise exactness after the table expires, while making this backend behave unlike the S3 one. The checker models an unknown outcome as "may apply at any time after the call, or never".

### S5. Nothing that reveals state leaves before it is durable

The host answers `Persist` writes in order. The core holds back, behind the persist that records it, every vote and append reply, every vote request (so a candidate never counts its own vote before it is synced), and a leader counts its own log toward a commit only up to what is synced. A truncation lowers what is known durable at once. A replica restarted from its disk starts with commit and applied at zero and re-applies as the leader tells it the commit index (slice 1 keeps the registers in memory; slice 2 persists them).

### S6. The simulation and the checker come first, with planted faults

`oss_state::sim` (feature `sim`): one thread, a virtual clock, a seeded generator, so one seed is one run. It injects lost, duplicated, delayed and reordered replica messages; whole, one-way and leader-targeted partitions; crashes that keep a random prefix of unsynced writes; restarts from the disk; replicas ticking at different rates; clients that time out. It checks online one leader a term, equal applied-entry digests at equal indexes, and log matching; and it records every client call and checks each key's history for linearizability (Wing and Gong with Lowe's memo, an unknown outcome as "maybe"). Four planted faults (`Bug`) must each be caught: a read without the quorum round, replies before the persist is synced, a vote never written down, a follower keeping a conflicting entry. A gate nobody has seen fail is not trusted.

### S7. Bounds

An append message holds at most `max_batch_entries` entries and `max_batch_bytes` bytes (one entry may exceed it). A leader refuses with `Busy` past `max_uncommitted_bytes` of uncommitted operations. The registers are bounded by `max_bytes`, charged as `MemState` charges. **Slice 1 does not compact the log and keeps the registers in memory:** it is a verified core, not a deployable store. Slice 2 adds the disk (log, hard state, snapshots). Its on-disk register store is a design in its own right (a catalog of about 100 GB cannot sit in memory, snapshots must stream from a checkpoint in bounded memory, a new replica must catch up from one, and an LSM dependency conflicts with the dependency and `unsafe` rules), so **slice 2 starts with its own ADR**.

### S8. Order of work

1. Core, in-memory log and registers, simulation, checker, conformance through the seam. Done with this ADR.
2. Persistence (its own ADR first): log with CRC and group fsync, hard state, registers on disk, snapshots, crash at every I/O point in the simulation.
3. Transport service and client: leader redirect, retry, a `StateStore` over the transport; the role in `oss-node` behind a bootstrap provider name and persisted settings (election and heartbeat ticks, batch bounds, uncommitted cap, byte cap).
4. Change feed: apply emits (log index, key, generation, op); the resume token is the apply index; served from the retained log; a token below the compaction floor answers `TooOld` and the reader re-lists; per-subscriber bounded cursor, a slow reader is dropped.
5. Membership change by single-server steps (learner, catch-up, promote, remove), under the simulation.
6. Ordered ranges, split and move (ADR 0900 slice 6): a root group, a range map with a map epoch, one group per range, quiescing of idle groups (which interacts with stickiness and pre-vote and gets its own scenario).

## Cost

**Object-store requests: none.** The crate names no store type (a test scans its sources). The state role replaces register requests with transport messages and disk writes; the request-budget rows for those are slice 3's.

**CPU of this slice** (release build, sandbox, provisional, one thread): the calm 3-replica run of `tests/sim.rs` answers its operations in well under a second including the checker; no number is claimed for a deployed node. The cost to measure in slice 3 is per write: three fsyncs (one per replica) and one cross-AZ round trip, 2 messages out and 2 in at the leader.

## Consequences

- **Easier:** every register protocol keeps its code; a state backend that spans AZs lets `ebs` indices be accepted (ADR 0901 Q3); one core shared by the root group and every range.
- **Harder:** we own a consensus implementation. Mitigated by the simulation, the checker and the planted faults, and by a stated fallback to raft-rs.
- **Ruled out:** an exactly-once client layer; lease reads in the first build; an object store anywhere under the state role.

## Review

Two independent reviews, briefed with the requirements: both chose a hand-written sans-IO core over openraft, both kept the ambiguous-`Err` contract over request-id dedupe, both required the leader to draw the generation, both named the on-disk register store as the biggest hidden cost, and both asked that lease reads wait. One asked for a storage seam in the first slice so the simulated and real disks share it: the `Persist` and `Synced` pair is that seam. One noted that quiescing belongs to the multi-group slices.
