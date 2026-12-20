# 0900: EBS mode: block volumes as the durable tier, with pluggable state, shard copy and log durability

**Status:** Accepted after independent review, 2026-12-07, for the branch `feature/ebs-mode`. The owner decides when it moves to `main` (Huy, 2026-12-07). Two independent reviews rejected round 1 and round 2. In round 3 one accepted and one asked for small changes, all of which were made, and a tie-break review accepted. The mode knowingly trades "S3 requests are the bill" and "nodes own nothing", which the owner asked for. Slices 4 and 5 need their own ADRs. Their findings are answered in "Changes after review" at the end.

## Context

Huy asked (2026-12-07) for a mode where block volumes (EBS) are the durable tier instead of an object store. It must keep read/write separation, make index management more scalable, and make both the state store and the way shard data is copied pluggable. Multi-AZ is in scope.

Today the object store does three jobs:

1. **State:** registers holding descriptors, names and tombstones, aliases, settings, shard heads, commit registers, bucket manifests and leases. They are fenced by `create_if_absent` and register CAS ([ADR 0007](0007-registers.md)). Every multi-register change (name claim and tombstones, alias mutations, bucket joins, change stripes) is an ordered protocol over single-key CAS. None needs a transaction.
2. **Shard data:** immutable segment blobs, plus a commit manifest that names them.
3. **Durability of an acked write:** the per-node write log, one conditional-create PUT per slot.

On EBS each node owns a private volume in one AZ, so nothing is shared. Jobs 1 and 2 need their own mechanism. Job 3 has to replicate across AZs, or an AZ loss loses acked writes.

Scale target, from project memory: about 10M tenants with about 10 indices each, and hundreds of nodes per cluster. The catalog is O(indices); at an assumed ~1 KB a descriptor that is about 100 GB. etcd's suggested maximum is 8 GiB and its default request limit is about 1.5 MiB. etcd and Consul are each one Raft group, with every write going through one leader. Neither holds the catalog at that scale.

## Decision

### 1. Three plugs

| Plug | Contract | Backends, in build order |
|---|---|---|
| `StateStore` | per-key linearizable registers: create-if-absent, CAS on an increasing generation, conditional delete, linearizable read; one bounded prefix listing with each register's stored length, consistent per key but not a snapshot (as on S3); each backend's largest value; an `Err` from a write is ambiguous. Later: an ordered change feed with a resume token | S3, fs and emulator registers (today's, adapted); an in-memory store for tests and simulation; etcd or Consul for development and small clusters; a built-in `state` role |
| `ShardCopier` | make the immutable files of commit N of shard S present on node X, by name and checksum; resumable; rate-limited | peer pull over the transport (warm copy generalised); S3 as relay; EBS snapshot restore for bulk bootstrap |
| `LogDurability` | an acked write survives what the mode promises | S3 PUT (today); local fsync plus a quorum of peer logs in other AZs (EBS default); local fsync only (an explicit setting) |

Bootstrap configuration names the provider for each plug (node-local, like the store endpoint). Every operational knob after that is a persisted cluster or index setting.

### 2. The state store keeps today's registers and protocols, and nothing more

- **Same contract as S3 registers.** Every existing protocol runs unchanged on any backend that passes the conformance kit: name claims and tombstones, alias mutations, bucket joins and bucket commits, change stripes, shard heads and commit registers. No multi-key transaction is introduced, so none is assumed.
- **Fencing is unchanged:** conditional writes on shard heads and commit registers, as today (for a handoff, [ADR 0108](0108-a-moving-shard-is-opened-before-its-head-changes-hands.md)). The state store needs no node-epoch argument. Moving heads off the state store, for example onto writer logs, is out of scope. It would need terms, log sealing, head discovery and truncation, with a model check, in its own ADR.
- **No routing table.** Placement stays computed by rendezvous over membership. Node attributes carried in membership records weight the rendezvous: free disk, drain, zone. Weights are quantised, with hysteresis, so drift does not move shards. That is O(nodes) state, with no full routing table. Weights alone cannot move one large shard off a full node, so a sparse override set may be needed. If it is, it gets its own ADR.
- **No global copy-state map.** Each node keeps one holdings record: chunked registers naming the **shards** (not commits) it holds a copy of. It is rewritten only when that set changes, at placement rate, not publish rate. That is O(its holdings) per node, never a cluster-wide table. Which commit each holder has travels over the transport; repair reads the commit from the commit register.

### 3. The built-in `state` role: per-key registers on an ordered-range multi-Raft

The contract is per-key linearizability, so keys partition freely. There is no tenant scoping, so cluster-global names, cross-group aliases, shared bucket stripes and cluster-scoped metadata need no special case. Its own ADR covers the details before slice 4 is built. This section fixes the shape:

- **Ordered ranges, not hashes.** Keys stay in byte order, split into contiguous ranges (CockroachDB and TiKV style). A range splits by size and load. A prefix listing touches only the ranges that overlap the prefix, usually one, so its cost does not grow with the partition count.
- **Root group.** 3 or 5 voters across 3 AZs hold the range map, which records each range's boundaries, the nodes hosting it and a map epoch. Membership records live here too. It is the only single-leader component and stays O(nodes) plus the range count.
- **Ranges.** Each range is a 3-replica Raft group, one replica per AZ. A client caches the range map. A replica answers a key outside its range with a redirect that carries the map epoch.
- **Linearizable reads.** A read goes through ReadIndex, a leader quorum check, so a deposed leader or a removed replica never serves a stale shard head or commit register. Lease reads are allowed only under a stated clock-drift bound, and only if the simulation tests cover them.
- **Generations travel with the key.** A register's generation is stored in its value record. It is never taken from a Raft log index or a per-group counter, so it survives splits and moves unchanged. A register created after a delete draws a random first generation, as object-store registers do, because the stored one went with the delete.
- **Split and move** are Raft membership changes: add a learner, catch up, promote, remove the old replica. The root group records the new ranges with a map-epoch bump. A write in flight during a move gets a redirect, and that write's outcome is ambiguous like any other error.
- **Write rate.** It is today's register write rate: commit-register swaps per publish, fewer with node packs and node-level commits, plus admin. As an unmeasured example, 100,000 shards publishing once a second spread over 1,024 ranges is about 100 writes a second per group.
- **Idle cost.** An idle index makes zero state operations: readers watch, they do not poll. An idle Raft group quiesces and sends no heartbeats, so the idle cost is per range, not per index.
- **Memory.** Each replica keeps its Raft log and an on-disk KV on the node's EBS volume, with a bounded cache. Values are bounded by `max_value()`. A record over a backend's bound (etcd: about 1.5 MiB) is split by its owner, or stays out of that backend.
- **Raft core:** hand-written and sans-IO, decided in [ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) (openraft was the candidate and is rejected there). We own ranges, storage and the API. Deterministic simulation tests in the FoundationDB style come first, plus an in-process linearizability checker. The in-memory backend is the base for both.
- **Placement:** the same binary runs the `state` role, on 3 ordinary nodes for a small cluster and on dedicated nodes at scale.

This is not OpenSearch cluster state. That is one manager holding all index metadata and the routing table, publishing every change to every node, and each node keeping the full copy. Here a change is one key's write to one group, and only the nodes watching that key hear of it.

### 4. Nodes stop owning nothing, so copies have rules

- **A commit is published only when it is safe.** The writer swaps the commit register only after the commit's files are on the minimum copy count (default 2) in at least 2 AZs, the writer included. The log is truncated past a commit only after that swap. An AZ loss then loses no acked, committed data.
- **Scale-in drains first.** A leaving node marks itself draining by CAS on its membership record. A draining node confirms no copies. The leaving node asks non-draining holders to confirm, and pin, commit ≥ N for each of its shards. It leaves only when the minimum count is confirmed without itself. A node holding a pin cannot itself leave until that shard has the minimum count elsewhere. A pin is released when the decommission completes, or when the decommissioning node's membership record is gone, whichever comes first.
- **A holder records before it counts.** A holder writes the shard into its holdings record, after the copy is fsynced, before it confirms the copy to the writer. So a counted copy is always in some holdings record.
- **A lost node is repaired from its holdings record.** When a node's membership ends without a drain, whether by a crash or an AZ loss, the repair coordinator reads its holdings record. The coordinator is the rendezvous winner over live nodes for the dead node's id. That costs O(that node's holdings). It copies each listed shard that is now below the minimum count. Nothing scans all shards. The dead node's holdings record and its membership tombstone stay until every listed shard is confirmed repaired, so a coordinator crash hands the work to the next winner. Pins it held are released only then.
- **The quorum log is fenced per node log.** There is one log per node. Its ensemble, the peer replicas holding it, is recorded in a register CAS'd whenever it changes, and the register carries the node's log epoch. Replicas refuse appends below that epoch. With 3 replicas across 3 AZs, the write quorum and the seal quorum are each 2, so they intersect. A successor bumps the epoch and seals on a seal quorum before it replays. A cooperative move of one shard off a live node reads no log: the holder publishes the shard's tail before the head moves (ADR 0108 T1). Replay follows today's rule, the head's named writers filtered by sequence number, bounded by the sealed epoch's last entry; term fences publish, not replay. The details are in [ADR 0901](0901-quorum-write-log-for-ebs-indices.md), which corrected this paragraph.
- **Housekeeping:** per-node GC against live manifests and pins, a checksum scrub that repairs from a peer, and disk watermarks fed into the rendezvous weights.

### 5. Order of work, each slice behind its own spec

Until slice 3 lands, data on local disk is only a cache. In the hybrid mode of slice 2, S3 stays the durable copy of every segment, and the slice-2 spec says so.


1. `StateStore` trait, an adapter over `BlobStore` registers, an in-memory backend, and a conformance kit with a planted fault for every check. No caller moves, and request counts are unchanged.
2. `ShardCopier` with peer pull, in a hybrid mode: state on S3, data on local disk.
3. Copy count, publish-after-copies, drain-then-confirm decommission, holdings records and repair, and disk weights in rendezvous. Required before any multi-node EBS run.
4. A change feed on `StateStore`, then the built-in `state` role as a single group, under deterministic simulation tests. Its own ADR first.
5. The cross-AZ quorum write log with epoch fencing, ensemble register and sealing, plus crash tests against the node-log fencing suite. Its own ADR first.
6. Ordered ranges with split and move, per-node GC, EBS snapshot bootstrap.

## Consequences

- **Easier:** running where an object store is not wanted, and swapping a state or copy backend without touching the roles. Every existing register protocol is reused as it is.
- **Harder, and traded:**
  - "S3 requests are the bill" becomes "state operations, cross-AZ bytes and provisioned IOPS are the bill" in this mode. As a rough example, at AWS's inter-AZ rate of about $0.01/GB each way, a node ingesting 10 MB/s with log copies in two other AZs moves about 52 TB a month across AZs, roughly $1,000 a month. Reader copies across AZs add to that. The meter needs cost classes for each mode before EBS slices can carry request-budget rows.
  - "Nodes own nothing" no longer holds: an AZ loss means re-copying data, not a cold start.
  - Publish-after-copies adds a cross-AZ copy to every refresh's visibility. The minimum copy count is an index setting. A value of 1 skips the wait and gives up AZ-loss durability for committed data the log has already trimmed, so the log keeps such commits until a second copy exists.
  - Raft uses leader election internally. It never decides shard ownership, which stays with conditional writes on shard heads.
- **Rules out for EBS mode:** a mixed Java/Rust fleet. The Java shell speaks only the S3 layout.
- **Invariants:** "fencing by conditional create, never a lock or lease" holds as conditional writes on the state backend. A Raft backend uses leader leases internally, and they never decide ownership.

## Changes after review (round 1, 2026-12-07)

Both reviews rejected the first text. Answers:

- **Tenant partitioning premise false** (no stable tenant id; global names, buckets, cross-group aliases and cluster metadata cross tenants): replaced by key-hash partitioning of a per-key linearizable register store, which is what S3 provides today, so every protocol runs unchanged (sections 2 and 3).
- **Heads off the state store missing terms, sealing, discovery and truncation:** withdrawn. Heads stay as CAS registers (section 2).
- **Partition epoch fencing unspecified:** removed. Fencing stays on heads, and the map epoch only routes requests.
- **A commit can be lost with an AZ:** a commit is published only after its copies exist (section 4).
- **Scale-in without a consistent copy count:** decommission by holder confirmation and pinning (section 4).
- **Placement versus no routing table:** weights from node attributes in membership, no per-shard overrides (section 2).
- **Idle cost, memory, register size per backend, cost numbers, quorum-log fencing:** sections 3, 4 and Consequences.
- **Kit gaps:** the race check reads back the winner and treats errors as ambiguous. New checks cover swap-from-absent, increasing generations, deleting an absent key, re-create through a swap, and two clients.

## Changes after review (round 2, 2026-12-07)

- **Key-hash ranges make prefix listing fan out to every partition:** replaced by ordered ranges, so a listing touches only the overlapping ranges (section 3).
- **Lease reads can be stale:** reads use ReadIndex (section 3).
- **Generations across a split:** generations are stored with the key, never taken from a log index (section 3).
- **Two decommissions can count each other:** drain by CAS first, draining nodes confirm nothing, and pin holders cannot leave (section 4).
- **Nothing restores the copy count after a crash:** each node has a holdings record, read once when it dies, at O(its holdings) (sections 2 and 4).
- **Per-shard terms on a per-node log:** the log is fenced by node epoch, with an ensemble register and intersecting write and seal quorums. Shard moves rely on head terms, not sealing (section 4). (Replay wording later corrected by ADR 0901.)
- **Slices 4 and 5 need their own ADRs:** stated in section 5.
- **Listing dropped the size:** `list` reports each register's stored length, as the object store does.
- **Kit:**
  - The no-winner race case accepts only the start value or one racer's value at a later generation.
  - New checks: listing after a delete, across two clients, at the exact page boundary, from a cursor before the prefix, and with sizes; conflicts name the generation actually held; `max_value` is accepted and one byte more is refused.
  - Each check has a planted fault, or the test file says why it has none.
  - The non-atomic race fault uses a barrier, not a sleep.

## Changes after review (round 3, 2026-12-07)

One review accepted and one asked for small changes. Both sets are made:

- **Holdings records name shards, not commits,** and change at placement rate (section 2).
- **Records are written before a copy counts.** The repair coordinator is named, and a dead node's record stays until repair completes (section 4).
- **Hybrid mode keeps S3 as the durable copy** until slice 3 (section 5).
- **Publish latency and the copy-count setting** are in Consequences.
- **The no-overrides ban is replaced** by a sparse override set behind its own ADR (section 2).
- **Raft first generation after a delete** is random (section 3).
- **Kit:**
  - `Conflict(None)` counts as ambiguous, and the race repeats until a round has a winner.
  - The kit now checks oversize creates, reads back a full `max_value` register, and checks a listed size after a swap and a cursor between keys.
  - The lost-update fault is deterministic.
  - The module doc says the kit is necessary, not sufficient.
