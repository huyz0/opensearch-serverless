# Quorum write log: a node leaving closes its own epochs

Status: built on 2026-12-20, found by the operator's EBS run on a real kind cluster (operator repository, thread "Test operator EBS mode on real kind").

## Problem

A writer's quorum log epoch is closed by the next process of the same node id, or by a successor taking its shards: both seal the epoch's fragment and need a seal quorum, two of its three replicas (the writer's own copy and two peers, [ebs-quorum-takeover](../ebs-quorum-takeover/SPEC.md) D1). Nothing closed an epoch when a node stopped cleanly. On kind:

1. `ebs-ingest-…-1` wrote an `ebs` index in epoch 2, peers `ebs-ingest-…c-0` and `ebs-search-…b-0`.
2. The operator scaled the zone in: the node drained, retired with epoch 2 open, and its disk was released.
3. The next scale-in drained `ebs-search-…b-0`, and its disk was released too.
4. A scale-out started the slot again under the same name on a new disk. Its first open had to close epoch 2: one replica answered the seal (`earlier quorum epoch 2 not closed: 1 replicas answered the seal, 2 needed`), and every open after that was refused. Every write to the node's shards failed, and so did a takeover of the shards it had owned (`replaying: the predecessor's quorum log: 1 replicas answered the seal`), for good.

No acked write was lost (the retire had published them), but the shards stayed unwritable.

## Decision

At retire, after the writer role published its shards and gave their heads back and before the transport goes, the node ends its quorum log: no epoch opens from then on, the epoch being written is ended when no window is queued or being written, and every epoch this process ended is closed in the register, one seal and one register write each, while its own copy and its peers still answer. This is the close the next process would make, made earlier by the epoch's own writer after its last append, as the degraded return already does (`end_degraded` then `close_ended`).

- A close that fails (no seal quorum now) is left to the next process, as before.
- The committer ends the epoch under its own lock (committer lock, then the log's, as the degraded return does), so no window starts on it; a retire with a window queued or being written ends nothing, and only further opens are refused (an append-path roll may still end that epoch later; the next process closes it).
- The seals wait at most what is left of the retire deadline (none once it passed), so the transport drop and the lease release still happen within the retire's grace. A retire with a zero timeout closes nothing.
- A refused open while retiring counts in `refused.terminal`; the `terminal` gauge stays false.
- No new setting: the close costs one seal round and one register write a node stop, nothing while running ([principles](../../principles.md#switches-and-defaults)).

Not in this change: a crash or a retire that overruns its deadline still leaves an epoch open, and a node and a peer both losing their disks after that still wedge it. Draining a node that holds quorum log replicas of other writers' open epochs does not wait for those writers to roll away.

## Acceptance criteria

- AC-1: after a retire, the epoch the process wrote is closed in the register at its last entry, and a later process of the same node id on a new disk, with one of the epoch's peers gone, opens and writes; without the retire it is refused `NotClosed`.
- AC-2: a retired log opens no epoch (`Terminal`), and hands the closed epoch to `take_closed`.
- AC-3: a retire while an append may be in flight (no epoch given, or not the one written) ends nothing and leaves the epoch open and writable; the committer's retire ends and closes an idle epoch and takes no further window.
- AC-4: a retire with both peers down closes nothing and leaves the epoch to the next process, which closes it as before.
- AC-5: a retire with no epoch opened makes no register request.
- AC-6: the node closes its quorum log at retire, after the shards are given back and before the transport is dropped, and logs whether every epoch closed.
- AC-7: a retire whose deadline has passed ends the epoch and makes no request; a later close with time left closes it.
