# oss-stock-manager

The cluster-manager side of stock OpenSearch's Zen2 coordination, so a Rust node can be cluster-manager-eligible in a stock cluster and, later, its elected cluster manager ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), phase 6). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.coordination`.

## Owns
The voting rules: voting configurations' quorums and vote collections (`voting`), the election strategy (`strategy`), the whole `CoordinationState` with join votes, client values, publish votes and commits (`state`), the persisted term and last accepted state behind a trait (`persisted`) and on the node's disk, incremental and checksummed, through the host's files (`disk`), pre-voting: the request and response at wire 3.10.0, the answer an eligible node gives and a candidate's round (`prevote`); the election timer (`election`), the start state (`gateway`), a new manager's first state (`elected`), the caretaker that stands, publishes and hands the role to a Java node, or its state to a full leader (`caretaker`), and who a Rust manager may hand the role to (`abdication`).

## Depends on
`oss-stock-cluster-state` for the `ClusterState` model, `oss-stock-coordination` for the shared messages (`Join`, `PublishResponse`, `ApplyCommitRequest`, `Rejection`), `oss-transport` for streams and `DiscoveryNode`. Nothing depends on it yet; `oss-node` will, only under its `stock` feature.

## Entry points
`src/lib.rs`: `CoordinationState`, `PersistedState`, `InMemoryPersistedState` and `DiskPersistedState` over `Files` (an error poisons it: the host reopens it from disk), `VoteCollection`, `ElectionStrategy` and `is_election_quorum`, `PreVoteAnswerer`, `PreVotingRound`, `PreVoteRequest`, `PreVoteResponse`. Tests, one binary `tests/it/`: `state.rs`, `publish.rs` and `prevote.rs` port the Java's rule tests, `safety.rs` its seeded cluster runs, `edges.rs` failed writes and bootstrap refusals, `abdication.rs` the abdication target and hand-over, `caretaker.rs` (over the bus in `caretaker_sim.rs`) and `caretaker_edges.rs` the caretaker, `disk.rs` and `disk_faults.rs` the disk state's restarts, incremental writes, damage and failed writes, `wire.rs` checks the messages against `tests/fixtures/`. Spec: [docs/specs/stock-manager](../../docs/specs/stock-manager/SPEC.md).
