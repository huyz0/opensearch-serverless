# oss-stock-leader

The work of an elected stock cluster manager, so a Rust node can stay the manager of a stock cluster that has no Java cluster-manager-eligible node ([ADR 0227](../../docs/adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.service` and the leader half of `org.opensearch.cluster.coordination`.

## Owns

The queue of cluster-state update tasks (`tasks`: priorities, batching by key, time-outs, the pending-tasks listing, a bound on queued tasks) and the service that runs one batch at a time over the current state, patches the versions of the state it produced and hands it to publication (`service`).

Not built yet: publication with diffs, joins and their validation, the followers checker, the lag detector, the reconfigurator, cluster bootstrap.

## Depends on

`oss-stock-cluster-state` for the `ClusterState` model. Nothing depends on it yet; `oss-node` will, only under its `stock` feature.

## Entry points

`src/lib.rs`: `TaskQueue`, `Priority`, `ManagerService`, `TaskExecutors`. Tests, one binary `tests/it/`: `tasks.rs` (the queue's order, batching, time-outs and bound), `service.rs` (batches, version patching, publication outcomes, stepping down). Spec: [docs/specs/stock-leader](../../docs/specs/stock-leader/SPEC.md).
