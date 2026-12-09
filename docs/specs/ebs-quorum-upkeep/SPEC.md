# Quorum write log: upkeep (ensemble change, cleanup, async)

Status: slice 4 of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) (Q7, Q8, "Garbage collection of sealed logs"). Decided on 2026-12-09 after two design reviews (both accept with changes) and a tie-break on two questions (see Design reviews). Slices 1 to 3: [ebs-quorum-log](../ebs-quorum-log/SPEC.md), [ebs-quorum-writer](../ebs-quorum-writer/SPEC.md), [ebs-quorum-takeover](../ebs-quorum-takeover/SPEC.md). Creating an `ebs` index still answers 501.

## Problem

After slice 3 a node's quorum log works and can be taken over, but nothing ever removes anything from it:

- The register keeps every epoch; `Ensembles::open` prunes only epochs closed empty, and only at the 64-epoch bound. A writer that ends more than about 60 epochs that held entries stops opening (`Full`).
- Each replica keeps every (writer, epoch) it ever held: at most 64 live epochs a writer (`MAX_EPOCHS`), past which it refuses. Trim (riding appends) drops entries below the trim inside an epoch, never the epoch itself, and a closed epoch is never trimmed further once its writer moved on.
- A dead node's quorum log is read only when a write reaches one of its `ebs` shards: no proactive take (the S3 log has one), and no janitor ever lets its epochs go.
- A failed peer is never replaced: the epoch ends at the next append it misses past the unknown cap, and the next open picks a new peer set (a new epoch is the only ensemble change).
- `index.translog.durability: async` is ignored on every index (validated, stored, not acted on); slice 4 keeps that (U5).

## What already exists

- Register `cluster/log-ensembles/<node>`: `floor`, epochs `open | closed(L)` with one fragment each; `open`, `close`; every `Err` re-read (2a, 3d).
- Replica: journal segments with compaction (a segment whose live bytes fall under a quarter is rewritten); state per writer: floor, highest, live epochs (start, last, lac, trim); `seal`, `read`, `recover`; trim rides appends (1a, 1b).
- Writer: `QuorumLog` tracks unpublished runs by (epoch, ordinal) and `on_published` trims; `close_earlier` and `take_closed` (3d).
- Takeover reader: `QuorumSource` closes open epochs and reads closed ones per shard up to `L` (3c).
- S3 analogues: the dead-log janitor (`oss_janitor::node_log`, seams `NodeLogs` and `Commits`; node impl `writer/dead_logs.rs`, pass `writer/dead_log_pass.rs`) and the proactive takeover pass (`writer/proactive.rs`), both run by two rendezvous reapers per dead node.

## Decisions

### U1. A live writer forgets its own complete closed epochs

- Candidates are only epochs whose opener nonce is this process's (`QuorumLog::wrote`) and that it tracked from their open; the list is what `take_complete` removes (`EpochState::complete()`: no tracked and no retained, pinned, run), kept in a pending-forget set until the register write lands. Never an absence test: a restarted process tracks nothing in its predecessor's epochs, which U3 settles.
- The forget rides the next `open` CAS (which already prunes epochs closed empty), and a standalone `Ensembles::forget` CAS runs only when the pending set holds epochs and no open came for a minute. Both run under the `QuorumLog` lock from `live.register`, never from `on_published` (refresh threads, committer lock).
- `Ensembles::forget(from, [(epoch, opener)])` drops only closed epochs, never an open one and never the register's highest epoch (3d's deposing reads the register: a zombie older process must still find the newer process's epoch). Idempotent; a conflict or `Err` re-reads and recomputes, never re-applies.
- Invariant: a forgotten epoch holds no record that is not published. Rule for any later code: runs of a shard are dropped from tracking only once that shard's published commit covers them (never on a fence or a lost admission).

### U2. Replicas drop forgotten epochs (pull, on a node thread)

A replica keeps the epochs the register lists. On a node running a replica, one upkeep thread (node crate) looks at writers holding an epoch below their highest at the replica. For each it reads `cluster/log-ensembles/<writer>` with one GET, at most once a minute a writer, backing off by doubling to an hour while nothing can be dropped, reset when the replica first holds a new epoch of that writer. It then calls `QuorumReplica::forget(writer, register_floor, listed)`, which stages one journal record `Forget{writer, at_or_below, keep}`: every held epoch at or below the register's floor and not listed is dropped, and the writer's local floor rises to the highest dropped epoch, so a late append or recover to it is `Fenced` and never re-creates it. A forgotten epoch is closed and below any open one, so the raised floor fences no live epoch. A read failure, an absent or a corrupt register drops nothing. No request is made under the replica lock, and the replica crate takes no store source.

Journal: a segment snapshot becomes authoritative for each writer's epoch set (epochs it does not list are dropped on replay, with their placed entries), and the writer's floor and highest always survive, even with no epoch left (they are the zombie fence). So a `Forget` whose segment was compacted away is not undone by an older segment's entries, and no hole is left.

Cost: one register GET a writer a minute, falling to one an hour, on a replica node, only while it holds a non-current epoch of that writer. Idle: zero.

### U3. Coverage pass: dead nodes, and the own node's earlier epochs

Built as the quorum implementation of the existing janitor seams (`NodeLogs`, `FencedLog`; keyed by (node, log class) as D8), reusing `Collector::published_past` (index deleted or re-created, unit retired, head still the dead node's = needed, commit at or above the run's max seq no) and `ProactiveTakeover`'s backoff:
- `fence` closes open epochs and reads each closed epoch's last header through `QuorumSource` (headers cached per (node, epoch): `L` never changes).
- A named shard not covered is opened through the opener (the proactive take); when every named shard is covered, `Ensembles::forget` (U1's rules; the swap is on the generation read when the shards were judged, so an epoch opened meanwhile conflicts and is judged again).
- **Discovery:** quorum epochs are not in the lease, so a dead `ebs`-only node is in no `dead_with_epochs` list and its lease is pruned after `DEAD_LEASE_PRUNE_TTLS`, orphaning its register (no LIST). The lease gains a marker (`quorum_log: true`) set by renewals once the node opened a quorum epoch; the refresh treats it as naming epochs (listed dead, never pruned); the reaper clears it by a lease swap after forgetting, as `forget_node_log` does (a returning node wins).
- The live node runs the same coverage check on its own register for epochs U1 cannot settle (an earlier process's, or ones holding runs of shards taken from it), rarely and with backoff, only while the register holds closed epochs. Covered shards' runs are dropped from tracking (U1's rule), which also ends 3e-ii's "unclean until restart".
- Before failing a take with `TakeoverError::Quorum` because every replica lacks an entry, the reader re-reads the register once: an epoch no longer listed holds nothing to read.

### U4. Ensemble change: out of this slice

Moved to a later spec. With U1 to U3 collecting epochs, ending an epoch is the ensemble change. Built later (its own spec, after the ADR's model check covers "ensemble CAS racing a close"): either a degraded roll (a peer failing N appends in a row, or dead in the lease view, ends the epoch on purpose and the next open's pick skips it for a cool-down) or in-epoch replacement with a closing mark. `Fragments(n)` stays refused. Known: an epoch closed at one copy (`closed_one_copy`) is not re-replicated.

### U5. `index.translog.durability: async`: deferred

Not built in slice 4. An `ebs` write with `async` is acked after quorum and fsync, as `request` is, the same as every index today (the setting is validated and stored, not acted on): never less durable than stock; only latency differs. A faithful `async` (ack after the own journal write and one peer's receipt, neither fsync awaited) needs a replica "received" answer, a contract change taken with Q5's deferred multi-run contract, after the ADR's `async` measurement. "Ack after the own copy only" is rejected: a process crash or AZ loss loses acked entries stock keeps.

## Sub-slices

- 4a: replica `forget` record, authoritative snapshots, floor kept (U2 replica side).
- 4b: `Ensembles::forget`, U1 (own complete epochs, riding open), node upkeep thread (U2 node side).
- 4c: U3 (lease marker, quorum `NodeLogs`/`FencedLog`, proactive take, forget, own-node coverage, reader re-read).
- docs/compatibility.md and ADR 0901 notes (Q7 ensemble change by rolling; Q8 deferred, faithful = received ack; GC by node-side upkeep, not at compaction; model-check scope adds "forget racing close and take") land with 4a.

## Acceptance criteria

- AC-1: a writer forgets, in its next open or a standalone CAS, every closed epoch it opened whose runs (tracked and retained) are all published; an epoch with a tracked or pinned run is kept; an open epoch and the register's highest epoch are never forgotten; a register moved meanwhile is re-read, never written over; deposing still works after many forgets.
- AC-2: a writer that ended 100 epochs with entries, each published afterwards, keeps opening (no `Full` from the register or a replica).
- AC-3: a replica drops an epoch at or below the writer's register floor that the register no longer lists, the unsealed third replica too, and it stays dropped after a restart even when the segment holding the record was compacted away (no resurrection, no `Corrupt`); a late append or recover to it is refused `Fenced`; the writer's floor outlives all its epochs; when the register cannot be read nothing is dropped; at most one register read a writer a minute, backing off to an hour, none for a writer whose held epochs are all current, and none under the replica lock.
- AC-4: a dead node's `ebs` shard with acked unpublished writes is taken proactively (no write needed); its epochs are forgotten once every named shard is covered; a dead `ebs`-only node is found with no LIST and its lease is kept while its register holds epochs and pruned after; a live node's register is never touched by the reapers.
- AC-5: an `ebs` index with `index.translog.durability: async` acks a write only after quorum, as `request` does; docs/compatibility.md records it.
- AC-6: a restarted process's lazily taken shard serves every acked write after U1 and U3 ran; 100 restarts in place and 100 takeovers of one shard never end in `Full`; a take racing a forget re-reads and loses no acked entry; runs of a shard taken from this process are dropped once its commit covers them.
- AC-7: request costs: U1 no extra register write beyond the open's except one standalone CAS when an open is a minute late; U2 as above; U3 one register read a dead node a try with backoff, one descriptor, head and commit read a named shard, header reads cached, zero once the marker is cleared; an idle live node and an idle dead (collected) node make no request.

## As built

- 4a (replica side of U2): `QuorumReplica::forget(writer, register_floor, listed)` stages one record `Forget{writer, through, kept, epochs}` (journal tag 6) and answers the number of epochs dropped once synced. Deviation from U2: the writer's seal floor is not raised. Each writer instead keeps, durably, what its register no longer lists: `through` (the register floor read) and `kept` (the listed epochs at or below it, at most `MAX_LISTED` = 64, the register's bound). An append or recover to an epoch at or below `through` that `kept` does not name is refused `Fenced`, held here or not, so a zombie append never re-creates a forgotten epoch even on a replica that never held it. A listed epoch is never fenced: raising the seal floor would have fenced a listed epoch below a dropped one and made an absent sealed epoch look like a recovery target. A read whose floor is below the last forget's changes nothing (a stale read lacks newer epochs), and `kept` never regrows at or below the last `through` (U1 drops epochs without moving the floor, so a stale read at the same floor would list a dropped epoch back). The fence is checked before the seal check, so a recover to a dropped epoch is `Fenced` even where it was never sealed. A forget never turns a seal-only writer into a counted one past the appenders' bound. A forget changes something (and writes a record) only when it drops an epoch or `through`/`kept` moved. Snapshots are authoritative for each listed writer's epoch set and carry `through`/`kept` (snapshot tag 7, written only once some writer forgot; tag 2 otherwise, so a journal that never forgot still opens under an older build; one that forgot does not: no rollback after a forget). Writers whose epochs were all forgotten still count toward `MAX_WRITERS` (their fencing state is kept for good), so the writer table stays bounded as before; retiring a collected writer's state is left to U3. `QuorumReplica::held_epochs` lists every writer holding epochs; `HeldEpochs::stale` (more than one held, or the one held sealed) chooses whose register the 4b thread reads. Deviation from U2's "below their highest": a replica left out of later ensembles holds one epoch equal to its highest and would never be checked. Known: a lone epoch never sealed at this replica (it was unreachable at the close) is not stale by this rule, so one such epoch a writer can stay until something else is held. Reviews (2, both "fix first", findings applied; a fix review then found the same-floor stale read and the seal-only bound, applied): writer table unbounded once emptied writers stopped counting; a listed but unheld epoch below a forgotten one was refused recovery; no fence when nothing was dropped; tag 7 broke rollback for every journal.

## Design reviews

Two independent reviews of the draft (2026-12-09), each briefed with the draft, the ADR, slice 3's spec and the code: both "accept with changes". Agreed: U1 restricted to this process's tracked-from-open epochs via `complete()` (the draft's absence test would forget a restarted process's epochs before their lazy take: acked writes lost), never the open or highest epoch, run under the log lock; the draft's premise that a taken shard's runs are dropped after the successor's publish is false (they are kept until restart), so a coverage check settles them; replica snapshots must become authoritative and keep the writer's floor (a `Forget` compacted away was resurrected by older segments' entries, or left a hole failing the open); drop condition from the register's floor, so the unsealed third replica drops too; no register read in compaction (it runs in the group-commit leader under the replica lock, and only-at-compaction is circular); a lease marker to find dead `ebs`-only nodes (their leases name no epochs and are pruned); U3 as the quorum implementation of the janitor seams; U4 out of this slice. Split, settled by a third review: replicas learn forgets by pull from a node thread (one self-healing mechanism, no contract change), not by a pushed action (missable, needs a fallback, a new action); `async` deferred (stock replicates before the ack; acking after the own copy is weaker than stock, and the faithful form needs a replica "received" answer). Order: replica side first, so AC-2 can hold once U1 lands.
