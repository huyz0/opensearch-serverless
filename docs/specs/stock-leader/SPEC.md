# Stock cluster leader, slice 1: the task queue and the service that runs it

## Serves

Milestone M5 resumed under [ADR 0227](../../adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md): a Rust node that stays the elected manager of a stock cluster with no Java cluster-manager-eligible node. Track C (the coordination leader) starts with what needs no routing; this slice is the task service every later piece submits to.

## Change

A new crate `oss-stock-leader` (layer 5, stock family), sans-IO, ported from 3.10.0's `org.opensearch.cluster.service`:

- `TaskQueue` (`TaskBatcher` over `PrioritizedOpenSearchThreadPoolExecutor`): each submission is one run ordered by `Priority` (the Java's six, names and bytes) then submission; a run that comes up takes every queued task of its batching key in submission order, and later runs of that key whose tasks were taken are skipped; a submission with a time-out leaves the queue with its tasks when it expires; draining removes every task; `pending` lists the executing batch, then every run still holding a task (`PendingClusterTask`: insertion order, priority, source, age, executing). Unlike the Java the queue is bounded: a submission that would hold more than the limit is refused whole, naming the count and the limit.
- `ManagerService` (`ClusterManagerService.runTasks`): one batch at a time over the last committed state through the host's `TaskExecutors`; a batch that changes nothing ends at once with each task's outcome (a missing outcome is a refusal); a changed state has its versions patched (`patchVersions`: version plus one, a fresh UUID, the routing table's and the metadata's versions plus one when they changed) and is handed to publication, and its tasks get their outcomes when the host reports the publication's end, every task failing `FailedToCommit` when it failed; nothing else runs while a publication is in flight. Not leading, a batch fails `NotClusterManager`; stepping down fails every queued task `NotClusterManager`, and a publication in flight still ends through its report. A task whose time-out passed fails `TimedOut` with that time-out.

Not changed: anything outside the new crate, the workspace member list and the docs. Not built: publication with diffs, joins, checkers, the reconfigurator, bootstrap, wiring into `oss-node`, `_cluster/pending_tasks`, slow-task logging (the host measures a batch).

## Acceptance criteria

- AC-1: runs come up by priority, then submission; a run takes every queued task of its key, earlier and later, in submission order; a run whose tasks were taken is skipped; submissions get task ids in order; an empty submission is refused.
- AC-2: a submission that would hold more than the queue's limit is refused whole with the count and the limit in its message; a batch handed out frees its room.
- AC-3: a submission's tasks expire together at its time-out, leaving the other tasks of its key queued; a task taken by a batch never expires; draining returns every task in submission order and leaves nothing to run or list.
- AC-4: the pending listing shows the executing batch first, then runs still holding a task, most urgent and oldest first, with ages from submission; priorities have the Java's names and bytes.
- AC-5: a batch that changes nothing ends with each outcome and publishes nothing; a changed state is published at version plus one with a fresh UUID, the metadata's or the routing table's version plus one only when it changed, and its outcomes come with the commit; a failed publication fails every task of the batch `FailedToCommit`; a report for another version is ignored; nothing runs while a publication is in flight.
- AC-6: not leading, a batch fails `NotClusterManager` without running; stepping down fails every queued task `NotClusterManager`; a queued task's time-out fails it `TimedOut` with that time-out.
- AC-7: the crate depends only on stock and core crates at lower layers (`scripts/check-layering.py`), and its line coverage is at least 95%.

## Test plan

- AC-1 to AC-4: `crates/stock-leader/tests/it/tasks.rs`.
- AC-5, AC-6: `crates/stock-leader/tests/it/service.rs`.
- AC-7: `scripts/tree-checks.sh`, `scripts/coverage.sh`.

## S3 request budget

None: the crate makes no request.

## Switch

None: nothing runs it yet.

## Risks

The bound is a constructor argument; the host's value and its memory reservation come with the wiring.
