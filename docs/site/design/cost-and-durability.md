# Cost and durability: the object store as the only tier

Everything durable, data and metadata, lives in the object store. A node is a cache with a CPU. This page explains why that is possible, what it costs, and the four ideas that make it safe: one metered door to the store, blocking I/O we can count, compare-and-swap as the only fence, and immutable blobs.

## Requirements this page answers

- **R1:** requests are the bill, so the number of requests must scale with nodes and bytes.
- **R3:** nodes own nothing and there is no leader, so correctness cannot depend on a lock someone holds.

## One door, every attempt counted

Only `oss-blob` may depend on an S3 client, and its store records each *attempt* in a meter, retries and failed attempts included (invariants I-1 and I-3). Tests then assert request counts: "this write issues exactly one PUT" is a test, not a hope. A client that retried internally would hide attempts from the meter, which is the main reason the S3 client is small and written here: the code that sends a request is the code that records it.

The rules that follow from the bill are mechanical where they can be:

- **LIST is priced like a PUT** and returns at most 1,000 keys. Every LIST call site carries a `// LIST:` justification, and `scripts/check-s3-access.py` fails the build without one. Keys are derived from data already held (an epoch, an ordinal, a name), not discovered.
- **No extra PUTs.** Information rides inside an upload that already happens. A PUT is never added to save the same number of LISTs or fewer.
- **Idle indices make zero periodic requests.** The test `an_idle_index_makes_no_requests` pins it (invariant I-4).
- **No data-dependent chain of fetches on a user-facing path.** Fan-out inside a round is free; depth is not. Budgets in [Request budgets](../../request-budgets.md) record both counts and round trips.

## Why blocking I/O and a small client of our own

The storage API is blocking. The choice was weighed against three alternatives and the reasons are recorded:

```mermaid
flowchart TD
    A[engine decodes memory<br/>a memory read cannot await] --> B[blocking store trait]
    C[hundreds of requests in flight a node<br/>not tens of thousands] --> B
    D[metering must see attempts<br/>not calls] --> E[own client, own retries]
    F[fencing needs conditional create<br/>reported as a distinct outcome] --> E
    B --> G[one bounded fetch executor per node]
    E --> G
```

- The engine reads plain byte slices over files its pager fills on first touch. A memory access cannot `await`, so an async directory would have coloured every caller. What sets the request count is not the I/O model but batching: a query announces the ranges it will read, and the page cache fetches them as one merged, parallel batch.
- A node's concurrency is hundreds, not tens of thousands. At 20 to 60 ms a request (provisional), 256 threads in flight sustain roughly 4,000 to 12,000 requests a second per node, above what S3 serves per prefix. Threads cost little resident memory.
- A general SDK, a multi-cloud object-store crate, or a hand-built async client each lost on at least one of: retries hidden inside the client (so per-attempt metering needs extra hooks), a large dependency tree compiled by every build, request patterns chosen for us, or an async runtime for concurrency the node does not need yet.
- The price: the repository owns SigV4 signing, retries and the XML of list and error bodies, checked against published signing vectors and an in-process emulator. If a measured workload needs more than about 1,000 requests in flight on a node, the fetch executor gets an async backend; callers hand it batches of ranges and do not change.

## The only fence: compare-and-swap on a blob

There is no lock, lease or leader election for correctness. A *register* is a small blob updated by compare-and-swap: an 8-byte generation followed by the value. On S3 the conditional write is the fence: `If-None-Match: *` for a create, `If-Match` for a swap and a delete. A store remembers the last generation it read or wrote (up to 10,000 registers), so a swap from a known version is one PUT; a stale entry costs one refused PUT, never a wrong write.

```mermaid
sequenceDiagram
    participant A as writer A (paused)
    participant B as writer B (successor)
    participant S as object store
    B->>S: conditional create of the next log slot
    S-->>B: created
    Note over A: wakes, believes it still owns the shard
    A->>S: conditional create of the same slot
    S-->>A: 412, already exists
    Note over A: nothing more lands
```

That is why a paused or partitioned writer is "already safe": its next write is refused by the store, whatever it believes. The tests `a_fenced_writer_lands_nothing_more` and `a_fence_from_a_stale_lease_is_searched_for_again_above_the_deleted_slots` pin it (invariant I-7). A local directory store has no conditional rename, so for a single-host deployment only, writers take a file lock; nothing on S3 uses one.

## Immutable blobs

A segment is uploaded as one immutable blob and never rewritten (invariant I-6): its name is its version, so a cache entry never goes stale and a half-finished upload is simply unreachable. A blob becomes *visible* only when a register names it. That separates the two failure modes cleanly:

- A crash before the register swap leaves an unreachable blob, which a collector may delete later.
- A stale writer's blob is inert for the same reason: it is never named.

Small segments from many shards can ride one blob (a *node pack*) written by create-if-absent under a computed name, `packs/<node>/e=<epoch>/<ordinal>`. A pack is reachable only through a shard's register swap, and a swap made long after its pack landed is refused, which is what lets a future collector delete a pack that nothing names. Names are derived: the epoch is the wall clock at writer start, ordinals count up, and a per-node ledger register records how far collection has got, so there is no LIST. In a soak of 1,000 shards, packs cut a publish from 2.0 PUT-class requests to 1.02 (provisional, on the emulator; [pack-cost-soak](../../specs/pack-cost-soak/SPEC.md)). Packs are a switch and stay off by default: a lone publish waits a linger (50 ms) for company, a real cost, and the collector must exist before packs can be on anywhere.

## Bounded by construction

The repository allows `unsafe` only in guaranteed-safe patterns, each block with a `SAFETY:` comment, and every allocation on a request path states its bound with `// ALLOC:`. That is the cost-side companion of the memory rule in [Growth and failure](growth-and-failure.md): neither requests nor bytes are left to emerge from load.

## Trade-offs accepted

| Choice | Gains | Pays |
|---|---|---|
| One metered door | Exact counts, a place to enforce LIST and cost rules | Every dependency on S3 must go through it |
| Blocking I/O | Matches the engine, exact metering, simple bounds | A ceiling of about a thousand requests in flight a node |
| Own S3 client | Per-attempt metering, conditional-create outcomes | Owning signing, retries and error parsing |
| CAS instead of leases | Safe under pauses and partitions | A refused write is possible, so writers must handle 412 |
| Immutable blobs | No stale caches, safe crashes | Garbage that a collector must reclaim |
