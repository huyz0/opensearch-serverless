# Stock cluster leader: the task queue, the service that runs it, the publication round, joins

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

Joins add `execute_joins` and `validate_join` (`JoinTaskExecutor.execute` for a manager already elected, and `addBuiltInJoinValidators`):

- Not the elected manager in the state, every join fails `NotClusterManager`.
- A node already in the state as the same process with the same roles succeeds unvalidated. Any other is checked (the major version barrier once the state is recovered, then the validators) and added, unless a node of another id has its address or a node of its id is another process (`validateAdd`), each refusal in the Java's words and with the Java exception's name (`IllegalStateException`, `IllegalArgumentException`, `NodeDecommissionedException`, which a joiner acts on). Leading, every batch yields a state to publish, changed or not, as the Java forces a publication so a joining node finishes its join and follows this manager.
- The validators: the node's version must be compatible with the cluster's highest and lowest, which for a cluster this node leads means 3.10.0, the one version the transport accepts; every index must have been created at a version the node reads (not after its own, not before 2.0.0; `index.version.created` holds the masked id, as `Version.id` writes it, and an index without a readable one refuses the join); a node with the decommissioned attribute value may not join while the decommission is draining, in progress or successful. Remote-store nodes (a state and a segment repository attribute) and remote-publication nodes (a state and a routing-table repository attribute) are refused, and so is every join to a state that holds one, as this manager publishes over the transport only and keeps no repository metadata for them. The cluster's lowest and highest versions are taken before the batch: with one accepted version they cannot widen.
- A cluster-manager-eligible node that joins gives its id to a voting exclusion that named it before it had one (`_absent_`), the last of that name when several join, which changes the metadata.

Electing this node (`becomeClusterManagerAndTrimConflictingNodes`) stays the caretaker's elected state. Auto-expanding replicas and the post-join reroute are the host's, through `oss-stock-allocation`, on the state returned.

Not changed: anything outside the new crate, the workspace member list and the docs. Not built: the join requests' transport side (pending joins, `join/validate` sent to the joiner), checkers, the reconfigurator, bootstrap, wiring into `oss-node`, `_cluster/pending_tasks`, slow-task logging (the host measures a batch).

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
- AC-13: a node not leading fails every join `NotClusterManager`; new nodes are added in order, a node joining twice in a batch is added once, a known node succeeds unvalidated and a known node with new roles is replaced; a batch that adds nothing, even one whose joins were all refused, still yields the unchanged state to publish.
- AC-14: a node at another version is refused in the Java's words for the major barrier once recovered and for the highest and lowest versions otherwise; an index created after the node's version or before 2.0.0 refuses it, one at 2.0.0 or with no version does not; a node with the decommissioned attribute value is refused while draining, in progress or successful and accepted otherwise; an index without a readable created version refuses it; remote-store and remote-publication nodes are refused, a node with one repository attribute alone is not, and a cluster holding a remote node takes no join; a node clashing by address or by id with a node of the state or one added earlier in the batch is refused with `IllegalArgumentException`, the decommission refusal is `NodeDecommissionedException`.
- AC-15: a joining cluster-manager-eligible node fills in the id of the exclusion naming it, the last of the name winning, and the metadata is reported changed; a data node of that name changes nothing.
- AC-7: the crate depends only on stock and core crates at lower layers (`scripts/check-layering.py`), and its line coverage is at least 95%.

## Test plan

- AC-1 to AC-4: `crates/stock-leader/tests/it/tasks.rs`.
- AC-5, AC-6: `crates/stock-leader/tests/it/service.rs`.
- AC-8 to AC-11: `crates/stock-leader/tests/it/publication.rs`.
- AC-12: `crates/stock-leader/tests/it/bodies.rs`.
- AC-13 to AC-15: `crates/stock-leader/tests/it/joins.rs`.
- AC-7: `scripts/tree-checks.sh`, `scripts/coverage.sh`.

## S3 request budget

None: the crate makes no request.

## Switch

None: nothing runs it yet.

## Risks

The bound is a constructor argument; the host's value and its memory reservation come with the wiring.
