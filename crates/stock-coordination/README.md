# oss-stock-coordination

The follower side of stock OpenSearch's Zen2 coordination, so a Rust node can join a stock cluster managed by a Java cluster manager, take its published cluster states and answer its checks ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), phase 1). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.coordination` and `org.opensearch.discovery`.

## Owns
The coordination messages at wire 3.10.0 (`wire/`: joins, start-join, peers, the compressed state payload of a publication or join validation, publish answers, commits, follower and leader checks, and the exceptions a follower answers with); the action names (`actions`); the stock discovery and fault-detection settings with the Java's defaults and bounds (`settings`); the term and version rules of `CoordinationState` for a node never elected (`state`); and the `Follower` state machine: `PeerFinder`, joining, publication and commit handling, the follower-check answers and the `LeaderChecker` (`follower/`). A cluster state is opaque bytes here: the `Applier` trait reads it.

## Depends on
`oss-transport` for `StreamInput`/`StreamOutput`, `DiscoveryNode`, task ids, deflate and `WireError`. Nothing else: core and stock crates only. Nothing depends on it yet; `oss-node` will, only under its `stock` feature.

## Entry points
`src/lib.rs`: `Follower` (fed `request`, `answered`, `connected`, `connect_failed`, `disconnected`, `applied`, `tick`; drained with `poll` for `Effect`s), `Applier` and `StateSummary`, `CoordinationSettings`, `actions::ANSWERED`, and the `wire` codecs. Tests, one binary `tests/it/`: `wire.rs` against Java-written bytes (`tests/fixtures/`), `follower.rs` one handler at a time, `contract.rs` what the host may rely on, and `sim/`, a seeded simulation with scripted Java-like managers. Spec: [docs/specs/zen2-follower](../../docs/specs/zen2-follower/SPEC.md).
