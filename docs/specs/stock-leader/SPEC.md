# Stock cluster leader: the task queue, the service that runs it, the publication round

## Serves

Milestone M5 resumed under [ADR 0227](../../adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md): a Rust node that stays the elected manager of a stock cluster with no Java cluster-manager-eligible node. Track C (the coordination leader) starts with what needs no routing; this slice is the task service every later piece submits to.

## Change

A new crate `oss-stock-leader` (layer 5, stock family), sans-IO, ported from 3.10.0's `org.opensearch.cluster.service`:

- `TaskQueue` (`TaskBatcher` over `PrioritizedOpenSearchThreadPoolExecutor`): each submission is one run ordered by `Priority` (the Java's six, names and bytes) then submission; a run that comes up takes every queued task of its batching key in submission order, and every other run of that key goes with it (the Java leaves such runs to be skipped later; here no run outlives its tasks, so runs never outnumber tasks); a submission with a time-out leaves the queue with its tasks when it expires; draining removes every task; `pending` lists the executing batch, then every run (`PendingClusterTask`: insertion order from 1, priority, source, age, executing, time in execution); `next_deadline_ms` gives the host's timer the earliest time-out. Unlike the Java the queue is bounded: a submission that would hold more than the limit is refused whole, naming the count and the limit.
- `ManagerService` (`ClusterManagerService.runTasks`): one batch at a time over the last committed state through the host's `TaskExecutors`; a batch that changes nothing ends at once with each task's outcome (a missing outcome is a refusal); a changed state has its versions patched (`patchVersions`: version plus one, a fresh UUID, the routing table's and the metadata's versions plus one when they changed) and is handed to publication with the tasks the executor refused, which are told at once (`notifyFailedTasks`); the tasks it took get their outcomes, with the batching key, when the host reports the publication's end, each failing `FailedToCommit` when it failed (`publishingFailed`); nothing else runs while a publication is in flight. Not leading, a batch fails `NotClusterManager` (no executor runs off the manager yet: the Java's `runOnlyOnClusterManager() == false` executors come with joins); stepping down fails every queued task `NotClusterManager` at once (the Java fails them as they come up, ADR 0227 decision 1), and a publication in flight still ends through its report. A task whose time-out passed fails `TimedOut` with that time-out.

Slice 2 adds `Publication` (`Publication`, and what `Coordinator.CoordinatorPublication` and `PublicationTransportHandler.PublicationContext` decide), one round per published state:

- Targets are the state's nodes, cluster managers first. A node gets a diff when the previous state held the same node (same id and ephemeral id) and no global block of the previous state disables state persistence, else the whole state; a diff the node refuses as incompatible (`IncompatibleClusterStateVersionException`) is sent again whole, any other failure drops the node.
- Each acceptance goes to the coordination state (`handlePublishResponse`, behind a `Coordination` trait the crate implements for `oss-stock-manager`'s `CoordinationState`); the first commit it returns is reported with the time since the start and sent to every node waiting for it, and later acceptances get it at once. A vote that came with an acceptance is kept for the host to handle after it applied the state (`handleAssociatedJoin`), and one that comes after a successful end goes to the host at once; a failed round hands back none; an acceptance with none is reported (`onMissingJoin`).
- Before the commit, once the nodes still in the round cannot make a publish quorum, every one of them fails ("non-failed nodes do not form a quorum"); a refused acceptance, a faulty node from the followers checker, or a failed send drops one node first. A cancel (the publish time-out) before the commit fails every node still in the round; after it, it ends the round without waiting.
- Each node other than the local one is acked once, with its failure if any (`onNodeAck`). The round finishes once it is complete and the local node acked (`localNodeAckEvent`): successful only when committed and applied by the local node, with the kept votes. Nodes still in the round may answer after the end and still get the commit; the host reads the nodes that applied once it applied the state itself.

`Bodies` writes what a round sends (`serializeFullClusterState`, `serializeDiffClusterState`): the `publish_state` request body for each form, no parent task and the deflated payload led by the whole-state flag, made on first use and shared by every node that gets that form; the diff is `ClusterStateDiff::between` the previous state and the new one. A body past the limit, plain or deflated, is refused.

Not changed: anything outside the new crate, the workspace member list and the docs. Not built: joins, checkers, the reconfigurator, bootstrap, wiring into `oss-node`, `_cluster/pending_tasks`, slow-task logging (the host measures a batch).

## Acceptance criteria

- AC-1: runs come up by priority, then submission; a run takes every queued task of its key, earlier and later, in submission order, and the key's other runs go with it, so a key submitted at two priorities over and over leaves no run behind; submissions get task ids in order; an empty submission is refused.
- AC-2: a submission that would hold more than the queue's limit is refused whole with the count and the limit in its message; a batch handed out frees its room.
- AC-3: a submission's tasks expire together at its time-out, leaving the other tasks of its key queued; a task taken by a batch never expires; draining returns every task in submission order and leaves nothing to run or list.
- AC-4: the pending listing shows the executing batch first, with its time in execution, then runs, most urgent and oldest first, with ages from submission and insertion orders from 1; the next deadline is the earliest queued time-out; priorities have the Java's names and bytes.
- AC-5: a batch that changes nothing ends with each outcome and publishes nothing; a changed state is published at version plus one with a fresh UUID, the metadata's or the routing table's version plus one only when it changed, a task the executor refused is told when the state is handed to publication, and the others get their outcomes, with the batching key, at the commit; a failed publication fails only those others `FailedToCommit`; a report for another version is ignored; nothing runs while a publication is in flight.
- AC-6: not leading, a batch fails `NotClusterManager` without running; stepping down fails every queued task `NotClusterManager`; a queued task's time-out fails it `TimedOut` with that time-out.
- AC-8: a round sends to cluster managers first; a node in the previous state gets a diff, a new or restarted node the whole state, and every node the whole state when the previous state's global blocks disable state persistence; faulty nodes given at the start get nothing; a refused diff is sent again whole, a refused whole state fails the node.
- AC-9: the first acceptance that makes a publish quorum commits: the commit is reported with the time since the start and sent to every node that accepted, a later acceptance gets it at once, a repeated answer is ignored; votes with acceptances come back with a successful end and a later one at once, an acceptance without one is reported; each other node is acked once; the round finishes successfully once every node applied, listing them.
- AC-10: a refused acceptance, a failed send or a faulty node fails that node; once the rest cannot make a publish quorum every node fails and the round finishes failed; the coordination state's own rules decide acceptances and quorums (a node not elected refuses every acceptance).
- AC-11: a cancel before the commit fails every node still in the round with the reason and finishes failed, and later answers are ignored; a cancel after the commit ends the round, which finishes when the local node applies, and a node accepting after it still gets the commit; a failed round hands back no votes; a local node that fails to apply fails the round; the local node must be in the published state; target states have the Java's names.
- AC-12: the whole-state body reads back as a full publication of the state; the diff body reads back as a diff that makes the state of the previous one; each is written once per round and shared; a body past the limit is refused.
- AC-7: the crate depends only on stock and core crates at lower layers (`scripts/check-layering.py`), and its line coverage is at least 95%.

## Test plan

- AC-1 to AC-4: `crates/stock-leader/tests/it/tasks.rs`.
- AC-5, AC-6: `crates/stock-leader/tests/it/service.rs`.
- AC-8 to AC-11: `crates/stock-leader/tests/it/publication.rs`.
- AC-12: `crates/stock-leader/tests/it/bodies.rs`.
- AC-7: `scripts/tree-checks.sh`, `scripts/coverage.sh`.

## S3 request budget

None: the crate makes no request.

## Switch

None: nothing runs it yet.

## Risks

The bound is a constructor argument; the host's value and its memory reservation come with the wiring.
