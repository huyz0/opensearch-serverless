# EBS mode: a node whose disk is gone answers not ready

Status: built on 2026-12-20. Found by the operator's EBS run on a real kind cluster (operator repository, thread "Test operator EBS mode on real kind").

## Problem

On kind, a slot's PersistentVolume was deleted and its data wiped while its Pod ran. The claim turned `Lost`, but the node kept answering `GET /_serverless/ready` with 200, and its lease still said `search`. The node recreates its local-copy subdirectories as it writes them, so it never noticed the disk was gone.

The operator replaces a lost disk only for a slot whose Pod is not Ready. It does this on purpose: a Ready Pod may still have the disk attached. So the slot was never replaced, and the node kept being asked to hold copies it no longer had.

## Decision

At start, a node with a local-copy directory claims it with a mark: the file `disk-mark` in that directory, holding a random id. If the file is there, the node reads it; if not, the node writes a new one, synced. From then on:

- `GET /_serverless/ready` reads the mark. If the file is missing, unreadable or holds another id, the node answers 503 with state `disk_lost`.
- The lease drops the `search` role while the mark is lost, as it does while the node drains. Coordinators stop ranking the node, and writers stop asking it to hold copies.
- Nothing else changes. The node keeps running and does not retire: whether its disk comes back is not its call. The operator replaces the slot when the claim is `Lost` and the Pod is not Ready.

Cost: one read of a file under 64 bytes for each probe and each lease renew. No S3 request and no setting ([principles](../../principles.md#switches-and-defaults)): the check has no downside to switch off. A node that cannot write the mark at start logs a warning and runs without the check, as it did before.

## Acceptance criteria

- AC-1: a mark claimed on an empty directory writes `disk-mark`; a second claim on the same directory reads the same id.
- AC-2: the mark reads present while its file holds its id, and lost once the directory is removed, the file is removed, or it holds another id. A directory recreated empty still reads lost.
- AC-3: `GET /_serverless/ready` answers 503 `{"ready":false,"state":"disk_lost"}` while the mark is lost, and 200 again once it reads present.
- AC-4: while the mark is lost, a lease stamp takes out the `search` role and keeps the others.
- AC-5: a node with no local-copy directory claims no mark, and its readiness is unchanged.
