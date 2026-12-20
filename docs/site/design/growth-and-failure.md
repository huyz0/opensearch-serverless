# Growth and failure: fleet, memory and idle cost

## Requirements this page answers

- **R3:** adding a node moves no durable state, losing one is a cold-start event, and there is no leader or control plane.
- **R2:** about ten million tenants of about ten indices each, almost all idle.
- **R4:** one tenant must not exhaust memory or the request budget of the others.

## A fleet with no coordinator

```mermaid
flowchart TD
    subgraph store[object store]
      L1[lease node A]
      L2[lease node B]
      L3[lease node C]
      M[members index]
    end
    A[node A] -- renew by compare-and-swap --> L1
    B[node B] -- renew --> L2
    C[node C] -- renew --> L3
    A -. refresh reads every lease .-> store
    P[every node computes the same owners<br/>rendezvous hash over live leases]
    store --> P
```

- **Membership is a lease blob per node**, renewed by compare-and-swap, naming the node's address, roles (`ingest`, `search`) and the log epochs it is writing. A revoked lease is not written over; a duplicate process under one id is refused; the same address is a fast restart. A lease is at most 2 KiB, and a fleet is sized for hundreds of nodes (512 by default), then another fleet.
- **Placement is a pure function** of the leases: rendezvous hashing picks a shard's writer and the ranked readers, with a hot-shard spread (a busy shard widens across more readers) and a preference for readers in the same zone. Every node computes the same answer from the same leases, so nothing is stored and nobody has to be told.
- **Document routing is a hash**: a 64-bit hash of the routing value picks a shard in a layout that can be fixed or adaptive (units that grow or split), bounded at 4,096 units a record.
- **Roles are build and start choices.** A node runs the roles `OSS_ROLES` names: `ingest` writes and owns shards, `search` serves searches and receives pushes, none coordinates only. Two pools behind one ingress let write and search load scale independently; see [Deployment](../../deployment.md).

Nothing here is a lock or an election. The shard's head, a register updated by compare-and-swap, is the fence.

## When a node dies

```mermaid
sequenceDiagram
    participant D as dead node
    participant R as reaper (first 2 live ingest nodes by hash)
    participant S as object store
    Note over D: lease lapses
    R->>S: read dead node's log header
    Note over R: header names shards with unpublished records
    loop each named shard, up to 16 at once
        R->>S: descriptor GET, head GET (skip if live owner or moved)
        R->>S: acquire head (fences dead node's epochs)
        R->>S: restore commit, replay log, publish
    end
    Note over S: janitor sees every shard published past, frees the log
```

The cost of a death should scale with nodes, not shards. The design therefore derives the set to recover from the dead node's own log header, which names each shard it logged records for. Most shards need nothing: a shard whose commit holds everything the node logged is durable already, readers read it whatever the head says, and the next write takes it lazily at no extra cost. Only shards with unpublished records have work outstanding.

Four options were weighed:

1. A per-node registry of claimed shards: rejected, the PUT scales with shards held and a crash between acquiring a head and writing the claim leaves a shard the registry misses.
2. A per-node summary object rewritten at acquire or publish time: rejected for the same PUT and a window of loss.
3. Lazy takeover only: zero new requests, but the dead lease and log stay until every shard is written again, every node keeps reading the dead lease on each refresh, and the first write to a hot shard pays for takeover inside its request. At 200 nodes refreshing every 10 s that is about 72,000 GETs an hour per dead node (provisional arithmetic).
4. **Derive the set from the log header, lazy for everything else** (chosen): no new object, no LIST, no PUT beyond a lazy take.

Safeguards: only designated reapers act (two by default, so a death costs O(reapers), not O(fleet)); each named shard is checked before it is taken; a pass takes at most 16 shards at once, each reserving the engine's worst case from the memory pool first, and never refuses a client; lazy takeover stays the correctness path, so a pass that did not run costs nothing but a later lazy take.

## The 10-million-tenant problem: most indices are asleep

Memory is bounded by what a node ever touched unless something lets go. Three levers keep idle indices nearly free:

- **Hibernation.** A writer shard unused for a configured time publishes what no commit holds, closes its engine and keeps its head. Its next write reads the head (one GET) and reopens at the same term: five requests, all reads, against fourteen for a takeover (emulator). Idleness is read from memory, so a pass over idle shards makes no request. Off by default, because a wake costs requests a shard that stays open does not.
- **Shared schemas.** A node holding thousands of open shards of a few mappings keeps one parsed mapping per distinct text. In one recorded measurement a 150-field mapping took about 210,000 bytes parsed, so 20,000 open shards of 100 schemas would hold about 4.2 GB in copies against about 21 MB shared (provisional, deterministic byte counts).
- **Buckets.** Small indices can share a bucket with one manifest register holding every member's latest commit, so a thousand small indices are not a thousand registers' worth of publishes. Buckets are off by default and fill by data size first (up to 1,024 members). The cost to weigh is that every member's checkpoint rewrites the whole manifest register.

## Memory is a budget, not a hope

Every node has a budget split into named pools: request bodies, query execution, write buffers, page cache, transport, and open indexes. A component reserves before it allocates. When a reservation fails the request is refused with 429 or held by backpressure; the process is never allowed to run out. I/O uses fixed-size pooled buffers (a few sizes such as 64 KiB and 1 MiB), per-request scratch is an arena reset at the end of the request, REST bodies, transport and object-store reads and writes are streamed in bounded chunks, and every queue has a capacity. Peak memory under load is a test (invariant I-17), and every allocation on a request path states its bound.

The open-indexes pool is charged for held shards, overlays and held records, and evicts least recently used indexes. Reservations that must not evict (the overlay's) are non-evicting try-reserves, so an unrelated index's open is not refused for them.

## One tenant must not spend the others' budget

The bill is requests, and one tenant's work can cost the store more than its neighbours'. Tenants are held to a budget with levels, in cost units (a PUT is 1, a GET 0.08) against a per-minute budget by tier, with a burst allowance. A tenant over budget for a minute moves up a level, and each further level takes two more minutes; five minutes under steps it down. What a level does (stretch publishes, wait for search slots, pace writes, refuse) acts only in `enforce` mode and only on that tenant's indices; the default is `observe`, so levels are computed and reported but nothing slows a tenant until the owner turns enforcement on. Pacing is an in-memory token bucket and adds no store request.

## Trade-offs accepted

| Choice | Gains | Pays |
|---|---|---|
| Lease blobs and hashed placement | No coordinator, no stored ownership | Every node refreshes and reads the lease set; a fleet is capped at hundreds |
| Reapers from the dead node's log | Death costs O(reapers), not O(fleet) or O(shards) | Needs the lease to name log epochs; lazy takeover remains the fallback |
| Hibernation | Idle memory freed, head kept | A wake costs five reads; off until measured |
| Buckets | Fewer registers for small indices | A whole-manifest rewrite on each member checkpoint |
| Memory pools | Overload becomes 429s, not crashes | Up-front work: budgets and streaming parsers instead of whole-body parsing |
| Observe-first tenant levels | No surprise throttling | Nothing is enforced until it is switched on |
| Opt-in `ebs` indices | Millisecond acknowledgements and sub-second takeover | Their nodes own data: a node drains before it leaves and a lost zone is copied again ([Failures and limits](../ebs/failures.md)) |
