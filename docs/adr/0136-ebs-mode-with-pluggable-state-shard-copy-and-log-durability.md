# 0136: EBS mode: block volumes as the durable tier, with pluggable state, shard copy and log durability

**Status:** Proposed. Built on the long-lived branch `feature/ebs-mode`, not on `main`, until the owner moves it (Huy, 2026-12-07).

## Context

Huy asked (2026-12-07) for a mode where block volumes (EBS) are the durable tier instead of an object store. It keeps read/write separation and gets more scalable index management. The state store and the way shard data is copied should both be pluggable. Multi-AZ is in scope.

Today the object store does three separate jobs:

1. **State:** registers holding descriptors, aliases, settings, commit heads and leases, fenced by `create_if_absent` and register CAS ([ADR 0007](0007-registers.md)).
2. **Shard data:** immutable segment blobs, plus a commit manifest that names them.
3. **Durability of an acked write:** the per-node write log, one conditional-create PUT per slot.

On EBS each node owns a private volume in one AZ, so nothing is shared. Jobs 1 and 2 need their own mechanism, and job 3 must replicate across AZs to keep an acked write through an AZ loss.

Scale target, from project memory: about 10M tenants with about 10 indices each, hundreds of nodes per cluster. The catalog is O(indices); at an assumed ~1 KB a descriptor that is about 100 GB. etcd's suggested maximum is 8 GiB, and etcd and Consul are each one Raft group with every write through one leader. Neither holds the catalog at that scale.

## Decision

### 1. Three plugs

| Plug | Contract | Backends, in build order |
|---|---|---|
| `StateStore` | registers: create-if-absent, CAS on a generation, conditional delete, read; a bounded prefix listing; later, an ordered change feed with a resume token | S3, fs and emulator registers (today's, adapted); an in-memory store for tests and simulation; etcd or Consul for development and small clusters; a built-in `state` role |
| `ShardCopier` | make the immutable files of commit N of shard S present on node X, by name and checksum; resumable; rate-limited | peer pull over the transport (warm copy generalised); S3 as relay; EBS snapshot restore for bulk bootstrap |
| `LogDurability` | an acked write survives what the mode promises | S3 PUT (today); local fsync plus a quorum of peer logs in other AZs (EBS default); local fsync only (an explicit setting) |

Bootstrap configuration names the provider for each plug (node-local, like the store endpoint). Every operational knob after that is a persisted cluster or index setting.

### 2. The state store holds intents and node epochs, never routing or data pointers

- **No routing table.** Placement stays computed by rendezvous over membership. A node joining or leaving is one membership write, not a reroute.
- **No commit heads.** Heads ride on each writer's quorum log as node-level commits, so state writes grow with nodes plus admin rate, not with shards times refreshes.
- **No copy-state map.** Which node holds which commit is announced over the transport, not stored.

### 3. The built-in `state` role is partitioned by tenant

Every state change we know of stays within one tenant: index create and delete, mappings, settings, aliases and alias swaps, plugin jobs. So the role is multi-Raft with transactions scoped to one partition, and needs no cross-partition two-phase commit:

- **A root group** of 3 or 5 voters across 3 AZs holds the partition map, cluster settings, node epochs and membership. It is the only single-leader component and must stay O(nodes).
- **Tenant partitions:** tenants hash into partitions (1,024 to start, doubled by splitting). Each partition is a 3-replica Raft group, one replica per AZ.
- **Watches:** readers and writers watch only the tenants they serve. A mapping change reaches only the nodes serving that tenant, and nothing waits for acks from the whole cluster.
- **Fencing:** a partition refuses a write stamped with a stale node epoch.
- **Raft core:** a maintained crate (openraft is the candidate). We own partitioning, storage and the API.
- **Placement:** the same binary runs the `state` role, on 3 ordinary nodes for a small cluster and on dedicated nodes at scale.

This is not OpenSearch cluster state. That is one manager holding all index metadata and the routing table, publishing every change to every node, and each node keeping the full copy.

### 4. Nodes stop owning nothing

Readers hold full copies, not caches of an authoritative store. EBS mode therefore needs a minimum copy count per shard, a decommission step before scale-in, disk-aware placement with watermarks, per-node GC against live manifests and pins, and a checksum scrub that repairs from a peer.

### 5. Order of work, each slice behind its own spec

1. `StateStore` trait, an adapter over `BlobStore` registers, an in-memory backend, and a conformance kit with a planted violation. No caller moves, and request counts are unchanged.
2. `ShardCopier` with peer pull, in a hybrid mode: state on S3, data on local disk.
3. Copy count, decommission, and copy-state announcements. Required before any multi-node EBS run.
4. A change feed on `StateStore`, then the built-in `state` role as a single group, under deterministic simulation tests.
5. The cross-AZ quorum write log, with crash tests against the node-log fencing suite.
6. Tenant partitions, per-node GC, EBS snapshot bootstrap.

## Consequences

- **Easier:** running where an object store is not wanted, and swapping a state or copy backend without touching the roles. The in-memory state backend makes deterministic simulation possible.
- **Harder:** "S3 requests are the bill" becomes "state operations, cross-AZ bytes and provisioned IOPS are the bill" in this mode. The meter needs cost classes for each mode before EBS slices can carry request-budget rows. An AZ loss means re-copying data, not a cold start.
- **Rules out for EBS mode:** a mixed Java/Rust fleet. The Java shell speaks only the S3 layout.
- **Invariants:** "fencing by conditional create, never a lock or lease" holds as a conditional write on the state backend. A Raft backend uses leader leases internally, and that stays inside the backend.
