# oss-stock-leader

The work of an elected stock cluster manager, so a Rust node can stay the manager of a stock cluster that has no Java cluster-manager-eligible node ([ADR 0227](../../docs/adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.service` and the leader half of `org.opensearch.cluster.coordination`.

## Owns

The queue of cluster-state update tasks (`tasks`: priorities, batching by key, time-outs, the pending-tasks listing, a bound on queued tasks) and the service that runs one batch at a time over the current state, patches the versions of the state it produced and hands it to publication (`service`), and one publication round: a diff or the whole state to each node, the commit on a publish quorum, acks, the end, and the bytes it sends, each form written once (`publication`); joins, validated by the built-in join validators and added to the state, and join requests as they arrive: validated by the joining node and submitted while leading, held while a candidate, refused while following (`joins`); the checks of every other node and the failures they find (`followers`); the nodes that lag behind a completed publication (`lag`); the voting configuration as eligible nodes join and leave (`reconfigure`).

The leader loop (`leader`): a caretaker's hand-over, join requests into tasks, batches into publications with this node's own target handled in place, the applied state, then the role to a Java node that can win or the voting configuration moved; stepping down and halting. Shard allocation through the host's `Allocator`: replica counts adapted in a join's state, the post-join and batched reroutes, node removal. The followers checker and lag detector, failed and lagging nodes removed. The metadata services' tasks (delete index now), each its own batch, run by `oss-stock-metadata` then rerouted, and answered once every node acknowledged their state (`leader::acks`).

Not built yet: cluster bootstrap.

## Depends on

`oss-stock-cluster-state` for the `ClusterState` model; `oss-stock-coordination` for the publication wire types; `oss-stock-manager` for `CoordinationState`, vote counting, the caretaker's hand-over and the abdication filter; `oss-stock-metadata` for the metadata services' executors; `oss-transport` for `DiscoveryNode`. Nothing depends on it yet; `oss-node` will, only under its `stock` feature.

## Entry points

`src/lib.rs`: `TaskQueue`, `Priority`, `ManagerService`, `TaskExecutors`, `Publication`, `Coordination`, `Bodies`, `ValidationBody`, `execute_joins`, `validate_join`, `JoinIntake`, `FollowersChecker`, `LagDetector`, `improve_configuration`, `Leader`. Tests, one binary `tests/it/`: `leader.rs`, `leader_edges.rs`, `leader_terms.rs`, `leader_routing.rs`, `leader_reroutes.rs`, `leader_checks.rs` and `leader_shards.rs` (the leader loop, over `leader_sim.rs`), `tasks.rs` (the queue's order, batching, time-outs and bound), `service.rs` (batches, version patching, publication outcomes, stepping down), `publication.rs` with `rounds.rs` (publication rounds), `bodies.rs` (what a round sends), `joins.rs` (joins), `intake.rs` (join requests), `followers.rs` (the followers checker), `lag.rs` (the lag detector), `reconfigure.rs` (the voting configuration). Spec: [docs/specs/stock-leader](../../docs/specs/stock-leader/SPEC.md).
