# 0136: EBS mode: block volumes as the durable tier, with pluggable state, shard copy and log durability

**Status:** Proposed. Built on the long-lived branch `feature/ebs-mode`, not on `main`, until the owner moves it (Huy, 2026-12-07). Review round 1: two independent reviews rejected the first text. Their findings are answered in "Changes after review" at the end.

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
| `StateStore` | per-key linearizable registers: create-if-absent, CAS on an increasing generation, conditional delete, read; one bounded prefix listing; each backend's largest value; an `Err` from a write is ambiguous. Later: an ordered change feed with a resume token | S3, fs and emulator registers (today's, adapted); an in-memory store for tests and simulation; etcd or Consul for development and small clusters; a built-in `state` role |
| `ShardCopier` | make the immutable files of commit N of shard S present on node X, by name and checksum; resumable; rate-limited | peer pull over the transport (warm copy generalised); S3 as relay; EBS snapshot restore for bulk bootstrap |
| `LogDurability` | an acked write survives what the mode promises | S3 PUT (today); local fsync plus a quorum of peer logs in other AZs (EBS default); local fsync only (an explicit setting) |

Bootstrap configuration names the provider for each plug (node-local, like the store endpoint). Every operational knob after that is a persisted cluster or index setting.

### 2. The state store keeps today's registers and protocols, and nothing more

- **Same contract as S3 registers.** Every existing protocol runs unchanged on any backend that passes the conformance kit: name claims and tombstones, alias mutations, bucket joins and bucket commits, change stripes, shard heads and commit registers. No multi-key transaction is introduced, so none is assumed.
- **Fencing is unchanged:** conditional writes on shard heads and commit registers, as today (for a handoff, [ADR 0108](0108-a-moving-shard-is-opened-before-its-head-changes-hands.md)). The state store needs no node-epoch argument. Moving heads off the state store, for example onto writer logs, is out of scope. It would need terms, log sealing, head discovery and truncation, with a model check, in its own ADR.
- **No routing table.** Placement stays computed by rendezvous over membership. Node attributes carried in membership records weight the rendezvous: free disk, drain, zone. That is O(nodes) state. There are no per-shard placement overrides.
- **No copy-state map.** Which node holds which commit is announced over the transport. Decisions that need a consistent answer ask the holders directly (section 4).

### 3. The built-in `state` role: per-key registers on a key-hash multi-Raft

The contract is per-key linearizability, so keys partition freely. There is no tenant scoping, so cluster-global names, cross-group aliases, shared bucket stripes and cluster-scoped metadata need no special case.

- **Root group.** 3 or 5 voters across 3 AZs hold the partition map: key-hash ranges, and which nodes host each partition, with a map epoch. Membership records live here too. It is the only single-leader component and stays O(nodes) plus the partition count.
- **Partitions.** Keys hash into ranges. Each range is a 3-replica Raft group, one replica per AZ. There are 1,024 ranges to start, and a range splits in two when it grows. A client caches the map, and a replica answers a key outside its range with a redirect that carries the map epoch.
- **Split and move** are Raft membership changes: add a learner, catch up, promote, remove the old replica. The root group records the new ranges with a map-epoch bump. A write in flight during a move gets a redirect, and that write's outcome is ambiguous like any other error.
- **Write rate.** It is today's register write rate: commit-register swaps per publish, fewer with node packs and node-level commits, plus admin. As an unmeasured example, 100,000 shards publishing once a second spread over 1,024 groups is about 100 writes a second per group.
- **Idle cost.** An idle index makes zero state operations: readers watch, they do not poll. An idle Raft group quiesces and sends no heartbeats, so the idle cost is per partition, not per index.
- **Memory.** Each replica keeps its Raft log and an on-disk KV on the node's EBS volume, with a bounded cache. Values are bounded by `max_value()`. A record over a backend's bound (etcd: about 1.5 MiB) is split by its owner, or stays out of that backend.
- **Raft core:** a maintained crate (openraft is the candidate). We own partitioning, storage and the API. Deterministic simulation tests in the FoundationDB style come first, plus an in-process linearizability checker. The in-memory backend is the base for both.
- **Placement:** the same binary runs the `state` role, on 3 ordinary nodes for a small cluster and on dedicated nodes at scale.

This is not OpenSearch cluster state. That is one manager holding all index metadata and the routing table, publishing every change to every node, and each node keeping the full copy. Here a change is one key's write to one group, and only the nodes watching that key hear of it.

### 4. Nodes stop owning nothing, so copies have rules

- **A commit is published only when it is safe.** The writer swaps the commit register only after the commit's files are on the minimum copy count (default 2) in at least 2 AZs, the writer included. The log is truncated past a commit only after that swap. An AZ loss then loses no acked, committed data.
- **Scale-in asks holders directly.** A decommissioning node asks candidate holders to confirm, and pin, commit ≥ N for each of its shards. It leaves only when the minimum count is confirmed without itself. This is synchronous and stores nothing.
- **Quorum log fencing.** Peer log replicas refuse an append below the shard's current term (taken from the shard head, as today). A successor seals the dead writer's log on a quorum of replicas (BookKeeper-style) before it replays.
- **Housekeeping:** per-node GC against live manifests and pins, a checksum scrub that repairs from a peer, and disk watermarks fed into the rendezvous weights.

### 5. Order of work, each slice behind its own spec

1. `StateStore` trait, an adapter over `BlobStore` registers, an in-memory backend, and a conformance kit with a planted fault for every check. No caller moves, and request counts are unchanged.
2. `ShardCopier` with peer pull, in a hybrid mode: state on S3, data on local disk.
3. Copy count, publish-after-copies, decommission by confirmation, and disk weights in rendezvous. Required before any multi-node EBS run.
4. A change feed on `StateStore`, then the built-in `state` role as a single group, under deterministic simulation tests.
5. The cross-AZ quorum write log with term fencing and sealing, plus crash tests against the node-log fencing suite.
6. Key-hash partitions with split and move, per-node GC, EBS snapshot bootstrap.

## Consequences

- **Easier:** running where an object store is not wanted, and swapping a state or copy backend without touching the roles. Every existing register protocol is reused as it is.
- **Harder, and traded:**
  - "S3 requests are the bill" becomes "state operations, cross-AZ bytes and provisioned IOPS are the bill" in this mode. As a rough example, at AWS's inter-AZ rate of about $0.01/GB each way, a node ingesting 10 MB/s with log copies in two other AZs moves about 52 TB a month across AZs, roughly $1,000 a month. Reader copies across AZs add to that. The meter needs cost classes for each mode before EBS slices can carry request-budget rows.
  - "Nodes own nothing" no longer holds: an AZ loss means re-copying data, not a cold start.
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
- **Kit gaps:** the race check reads back the winner and treats errors as ambiguous; new checks cover swap-from-absent, increasing generations, deleting an absent key, re-create through a swap, and two clients; a planted fault exists for each check.
