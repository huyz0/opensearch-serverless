# The write path

## Requirements this page answers

- **R1:** the number of PUTs must scale with nodes and write windows, not with shards or documents.
- **R3:** a node that dies, pauses or is replaced must lose no acknowledged write and must not be able to damage its successor.
- **R5:** a write should be searchable quickly, without waiting for a segment to be published.

## The shape of it

```mermaid
sequenceDiagram
    participant C as client
    participant Co as coordinator (any node)
    participant W as writer node
    participant L as node write log
    participant R as readers of the shard
    participant S as object store
    C->>Co: bulk request
    Co->>W: route each item to the shard's owner
    W->>W: apply to the shard's engine, stage records
    W->>L: one conditional-create PUT for the window
    L->>S: slot PUT (covers every shard on the node)
    S-->>W: created
    W-->>C: acknowledged
    W-)R: push the acknowledged records (node to node)
    Note over W,S: later, on refresh
    W->>S: segment blob(s), one immutable blob each
    W->>S: swap the shard's commit register
    W-)R: tell readers of the new commit
```

Any node can receive a request. A coordinator parses it, finds the owner of each shard from placement (see [Growth and failure](growth-and-failure.md)) and forwards; no proxy needs to know who owns what.

## One log per node, not per shard

A write is acknowledged after exactly one PUT to its node's write log, whatever the number of shards it touches (invariant I-5, pinned by `a_window_of_any_number_of_shards_is_one_put`). Writes from every shard a node holds share a *window*, and one conditional-create PUT lands the records of every shard in it.

Why not a log per shard? A shard's log would make the PUT count grow with the number of shards written, which at the design point (about ten million tenants, ten indices each) is the number that must not drive cost. A node log makes it grow with nodes and windows.

The price is latency and ordering work:

- A write waits for its window to close. That is a cost to the writing client, accepted for the PUT saving.
- The log is ordered per node, so within one shard the records must stay in sequence order. The engine assigns sequence numbers and records are staged in the same order, under the shard's slot lock. A failed commit releases the shard so nothing is acknowledged after a write the log does not hold.
- With one lock held across the wait, two requests to one shard never share a window: each waits its own. A pipeline lets a shard have several groups in flight, bounded by `OSS_WRITE_PIPELINE_DEPTH` (1 to 64; default 1, so the previous behaviour stands until a measurement says otherwise). Groups finish in ticket order, and a drop guard unwinds correctly on a panic.

## Fencing: how a paused writer stays harmless

Each log slot is created with a conditional create. The node's lease names the log *epochs* it is writing, and a successor fences the dead node's epochs before it replays them. A writer that was merely paused finds its next slot already taken and is refused. Nothing more than the refused request reaches the store, so no lock, lease or leader is involved in correctness (invariant I-7).

## Segments and commits

On refresh, the writer builds segments and uploads each as one immutable blob, then swaps the shard's commit register by compare-and-swap. A new segment costs one blob and one swap with no reads after the first (invariant I-6). Some points that matter for cost:

- **Lazy publish.** A shard's unpublished age is bounded (default one second, or the index's refresh interval), and nothing publishes without something to publish. An idle shard makes no request.
- **Small segments are merged** after a refresh so a commit lists a bounded number of segments. Merging makes no blob request and takes at most one merge's reservation from the open-indexes pool, one merge at a time per node (invariant I-19). It is on by default.
- **Node packs** (off by default) fold the small blobs of every shard a node publishes in one window into a single PUT. See [Cost and durability](cost-and-durability.md).
- **Commit staging** (off by default) removes the register swap from a routine publish: the commit's files are uploaded, and the register is written once per checkpoint age, not once per publish. The swap is the largest request class left once segments ride packs and the log is one blob a window, so this saves one request on every publish but one. The rule that keeps it safe: the log is trimmed behind the register, never behind a staged commit, so a staged commit is never the only home of a record. A crash loses the staged commit and nothing else. A successor opens from the register and replays.

## When the writer's data is read: push, not poll

Readers do not poll. After a write is acknowledged the writer pushes the records node to node to the readers subscribed to that shard, and after a publish it tells them of the commit. This is where freshness comes from, and where a poll per index would have turned idle indices into a request stream. How a reader makes pushed records searchable is on the next page.

## Alternatives the repository rejected

| Alternative | Why not |
|---|---|
| A write log per shard | PUTs grow with shards written |
| A per-node claims registry (a PUT per shard acquired) for finding a dead node's shards | The PUT scales with shards held, and a crash between acquiring a head and writing the claim leaves a shard the registry misses |
| Locks or leases to serialise writers | A paused writer still believes it owns the lock; the conditional create is stronger and needs no coordination |

## What it costs in numbers

[Request budgets](../../request-budgets.md) pins the cost of the key paths so a regression fails a test: for example, one write to each of four held shards then a publish of all four, the first take of a shard, and the round trips the first and the next write wait through. They are measured against the in-process emulator and marked provisional.
