# 0214: Retire disposable shard checkpoints before term sweeps reclaim their files

**Status:** Proposed

## Context

A cached manifest can survive a merge. Keeping it as a permanent pin retains
every input to that merge. Replacing it with the latest commit could introduce
new writes into a historical read. A separate flag checked immediately before
delete would still let an acquisition race the deletion.

## Decision

A standalone shard may have one disposable record outside its listing at
`checkpoints-v1/segments/<index>#<uuid>#<shard>/slot`. After the register
generation comes one state byte, a 16-byte big-endian operation ID and, for
a completed capture, the original commit manifest. Reserve (1) by conditional
create, then read the authoritative shard register and publish ready (2)
by generation swap. A generation-specific acquisition changes ready to held
(3) with its own durable operation ID. The caller persists unique IDs before
starting and serializes retries and release. Release by generation only after
all consumers finish. An expired capture requires a new checkpoint decision.

Enable `serverless.janitor.checkpoints` on all sweeping nodes and restart them
before using the library. Keep it enabled until all slots have been drained.
The default is off. When a previously watched candidate reaches the age
and pin-snapshot threshold, read its shard's slot once. Held names join
the regular pins before watch admission. Cancel an incomplete capture or
retire an overlapping ready record by conditional delete before reclaiming
any data. A conflict or failure stops the batch. A dry run never retires.

A capture missed by the slot read must read a live commit at least as new
as the sweep's. This relies on the existing rule against resurrection of
unreferenced older-term files. A capture already in flight must win its
swap against cancellation. Acquisition and retirement race on the same
generation. If retirement wins and data deletion then fails, the remaining
garbage can be collected in a later sweep.

## Consequences

One additional register GET per eligible shard sweep, at most one conditional
retirement, and no extra LIST or foreground write. A cold conditional
operation can need one additional GET for the ETag. One capture costs a
conditional create, one manifest read and one swap. Acquisition costs a
read and a swap. The caller supplies scratch space for the manifest plus
17 bytes. A small buffer or an exceeded pin cap stops reclamation.

This is a single exclusive hold for term GC. It cannot protect an index
against deletion, orphan purge or a mixed fleet of collectors. Do not expose
it as a branch. Node packs are refused and bucket commits are outside this
protocol. The caller must schedule another sweep after releasing a hold
on a rested shard. A lost owner must recover its operation ID or the hold
can leak. A future cluster catalog needs its own consistent cut and
protection across all deletion paths. Creating one slot per index would
defeat the cost goal.

## Independent review, 2026-12-15

Two independent reviews agreed this ADR stays Proposed. The request
cost holds: the slot is read only for a shard that already has a
deletion candidate. Durability does not: holds are honoured only on
nodes with the node-scoped `serverless.janitor.checkpoints` on, so one
collector configured otherwise deletes held files. Before acceptance,
either always read the slot (the same one GET) or refuse capture unless
a persisted cluster setting every collector reads is on, and specify how
a hold leaked by a lost owner is recovered.
