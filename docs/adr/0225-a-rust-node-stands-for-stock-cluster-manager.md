# 0225: A Rust node stands for stock cluster manager: a crate of its own, a local persisted state, and a caretaker before a leader

**Status:** Accepted after independent review, 2026-12-28. Two subagent reviews, each given the options and the code, not a conclusion. They agreed on all three questions, so no tie-break was needed; their corrections are in the text.

## Context

Phase 6 of [ADR 0218](0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) (milestone M5) is a Rust node elected cluster manager of a stock 3.10.0 cluster, then a cluster of Rust nodes only. D4 there already chose to port Zen2. Today `oss-stock-coordination` is the follower of a node never eligible: it keeps no persisted term, counts no votes and does not answer `internal:cluster/request_pre_vote`.

Facts from 3.10.0 that decide the shape:

- OpenSearch has no `voting_only` role. The `Reconfigurator` puts every live `cluster_manager` node it needs into the voting configuration, and such a node stands for election when it sees no leader (`PreVoteCollector`, `ElectionSchedulerFactory`).
- A pre-voting candidate ignores an answer from a node fresher than itself (`handlePreVoteResponse`), and `CoordinationState.handleJoin` refuses a join from a fresher voter.
- An eligible node must persist its term before a join leaves and its accepted state before a publish is acknowledged. Java writes the whole state only on a term change or first write and is incremental after, and persists the term, version and metadata (with the coordination metadata), never routing or nodes (`GatewayMetaState.LucenePersistedState`).

## Decision

1. **Crate.** The manager side is a new crate `crates/stock-manager` = `oss-stock-manager`, stock family, layer 4: it uses `oss-stock-coordination` (shared messages) and `oss-stock-cluster-state` (it builds and diffs states), both layer 2, and leaves layer 3 for `oss-stock-allocation`, which needs the routing model and moves to layer 3 when it is created. Allocation and `oss-stock-engine` (both layer 3) never depend on each other. The follower crate keeps its opaque-bytes contract.
2. **Persisted state.** A `PersistedState` trait; its implementation is a file under the node's data path (a node-local bootstrap value), written atomically (temp file, fsync, rename, fsync of the directory), incremental like Java's, holding the term, version and metadata, the node id and the cluster UUID. A node id that survives restarts keeps a dead entry out of the voting configuration. No S3 request and no object-store latency on a publication's acknowledgement. The trait leaves room for a remote store later, as stock has one.
3. **Order.** A node that votes but never stands is rejected: if it accepted a publication a surviving Java node missed, that node can never win (it ignores the fresher pre-vote and refuses the fresher join), so the cluster stalls with a quorum alive. The first usable step is a **caretaker**: the Rust node stands, can win, publishes its last accepted state in the new term so the others catch up, then abdicates to a Java eligible node with the start-join of `Coordinator.abdicateTo`; it needs no allocation or join tasks. Advertising the `cluster_manager` role puts a node in the voting configuration at once, so the role stays behind a node setting, off by default, until the caretaker passes the rig with the manager killed mid-publication.

Slices: (1) the whole `CoordinationState`, vote collections and quorums, the election strategy, the pre-vote messages, the pre-vote answer and round, the `PersistedState` trait with an in-memory implementation; (2) the durable local persisted state; (3) the caretaker, in a simulation then the rig; (4) a real leader: joins, node removal, publication with diffs, the followers checker, the lag detector, the reconfigurator, bootstrap; (5 and on) `oss-stock-allocation`, metadata services, then an all-Rust cluster against the stock REST YAML suites.

## Rejected

- Extending `oss-stock-coordination`: one crate would mix the follower's opaque state with the state model, and same-layer dependencies are refused.
- The leader inside `crates/node/src/stock/`: not testable sans-IO.
- Persisting in the bucket: one PUT per accepted publication per eligible node and per term change, and S3 latency on every acknowledgement.
- Straight to a full leader: nothing usable until allocation and join tasks exist.

## Changes after review

Both reviews corrected the layer (the first draft said 2 or 3) and the voter-only step; the second corrected "the full state on every accept" to Java's incremental write of metadata only.
