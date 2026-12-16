# 0215 Writable branches over sealed prefixes

**Status** Proposed

## Context

A manifest CAS can succeed just before the publisher crashes. A second
journal updated after publication can then miss the winning commit. A
document WAL also misses merges and metadata changes. With independent
mutable registers there is no single durable live cluster root to pin.

## Decision

Use a coordinated cut. Drain all publishers, settle WAL recovery and stop
all collectors before sealing the source prefix. Keep the source read-only
for the lifetime of every dependent deployment. Operators enforce the freeze.
The marker prevents accidental restarts by aware nodes. It cannot fence a
running node. Resume production in its own writable child.

A conditional create stores the source prefix and optional concrete index
in one small register. A first inherited CAS creates a child register. Every
later CAS addresses that child directly. A deletion leaves an empty register
so a delayed create cannot resurrect the base. The child preserves source
shard terms, releases ownership and uses a fresh pack namespace. GC sees
only the local inventory. Dropping a drained child permanently reserves its
name. A separate retryable purge deletes only its objects.

## Consequences

Fork cost is independent of descriptor count. Steady publication needs
no epoch read, WAL extension or notification. Cold inheritance can cost
an extra GET. The entire base stays allocated even for one inherited
index. Operators must track dependencies before reclaiming a base.
No branching from another child, timestamp replay or online cut is provided.

A live fork would need a different publication protocol covering every
metadata mutation, including merge-only publications, plus a GC barrier.
A best-effort event stream would leave an unrecoverable gap.

See [operations and request costs](../how-to/branch.md).

## Independent review, 2026-12-15

Two independent reviews agreed this ADR stays Proposed. The request
cost holds (a fork is one HEAD and one conditional PUT; publication adds
nothing). Fencing does not: the seal is checked only at boot, so a
writer or collector already running can overwrite or delete objects a
child depends on. Before acceptance, either make the seal fence running
nodes (a collector HEAD of the seal before a deleting sweep, and bumping
the source shard registers at seal so stale writers lose their CAS), or
the owner accepts an operator-enforced freeze.
