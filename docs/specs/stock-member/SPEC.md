# Stock member: a Rust node joins a stock cluster (M1)

## Serves

Milestone M1 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) ("Milestones, ordered for value"): phase 1, a Rust node that holds no data joins a running stock 3.10.0 cluster and follows it.

## Change

**Slice 1a, the coordination seam (AC-1 to AC-4).**
- A node setting `serverless.node.coordination` (`OSS_NODE_COORDINATION` in `names.tsv`), choices `serverless` (default) and `stock`, a `Bootstrap`-scope seam (ADR 0197) in `crates/node/src/profile/`, with its row in `docs/providers.md`. The node's start goes through it: `serverless` runs the binary's serverless start, the former body of `main`, unchanged. Until slice 1b, `stock` is refused at start with a reason; from 1b it runs `crates/node/src/stock/`, compiled only with the `stock` feature, and a build without the feature refuses it naming the feature.
- The seam returns a `Profile` that runs the node, so `main.rs` neither knows nor branches on the mode.

**Slice 1b, join and follow (AC-5 to AC-8, AC-12 to AC-15).**
- `crates/node/src/stock/`, declared from the profile, reads `cluster.name`, `node.name` and `discovery.seed_hosts` as a stock node reads them and binds the transport address the serverless node binds (`serverless.node.transport_addr`); the `cluster.fault_detection.*` and `discovery.*` keys keep the Java's defaults, and `node.attr.*` arrives with M2. It binds `oss-transport`'s server with the coordination actions as plain stock actions (no serverless MAC: a stock cluster's transport security is its own), and drives `oss_stock_coordination::Follower` on one thread with wall-clock ticks.
- The `Applier` decodes each published state or diff with `oss-stock-cluster-state`, keeps the accepted and the committed state in memory, shared (each read from at most the follower's state limit of inflated bytes; the decoded size is not bounded separately), and refuses join validation with a named reason when a custom does not decode, or when every node names a remote cluster-state and routing-table repository (the manager may then publish through the repository, which a member cannot read: `PublicationTransportHandler.newPublicationContext` stops checking the nodes once all had them).
- A TLS record on the transport is refused naming TLS, in either direction (a client hello to this node, an alert from a TLS-only peer).
- Roles announced: none (coordinating-only), so the stock manager places no shard on it. The transport handshake refuses any peer not at 3.10.0. The node carries `node.attr.oss_storage_hybrid` and `_ebs` only from M2.
- No bucket, no lease, no serverless loop starts in stock mode: the node makes zero object-store requests.

**Slice 1c, answers a member owes (AC-9 to AC-10).** The nodes-level transport actions a Java node sends to every member (`cluster:monitor/nodes/info[n]`, `stats[n]`, `usage[n]`, `hot_threads[n]`), answered from this node's own state and host, so `_cat/nodes`, `_nodes/stats` and `_stats` through a Java node have no node failure. The codecs are `oss-stock-wire`'s `nodes` and `stats` modules. Answered with what is true and nothing more: a member reports no JVM, HTTP or stock plugin; its indices stats are those of a node holding no shard. Refused by name: ingest and search pipeline info asked for alone (a Java manager checks a new pipeline's processors against every node that answers that request, so a member answering with none would fail every pipeline put; among other metrics, as `GET _nodes` asks, they are answered absent), and `cluster:monitor/stats[n]` (stock's cluster stats read the JVM figures of every node that answers). Shard-level broadcasts (`indices:monitor/stats`, refresh, flush) go only to nodes holding a shard, so none reach a member.

**Slice 1d, the rig run automated (AC-6, AC-8, AC-12, AC-13).** A stock-rig test that joins, follows 1,000 publications and a manager failover and leaves, checking the member's applied version and state UUID against the manager's; tests pinning that a serverless node serves no stock action and a member runs only its own threads; the handshake's refusal naming the version. REST on the member (AC-11) moved to M2's REST coordinator (ADR 0218, amended 2026-12-25).

Not changed: anything a `serverless` node does, answers or requests (`serverless.node.coordination` is a node-local boot value, not in the cluster settings registry, so `_cluster/settings` is unchanged); `WireVersion::ACCEPTED` and the action table of a `serverless` node.

## Acceptance criteria

- AC-1: with no `serverless.node.coordination` set, or set to `serverless`, `main` starts the same node as before: every existing test passes with no assertion edited, and the no-stock test run (`scripts/no-stock-tests.py`) passes.
- AC-2: `serverless.node.coordination: stock` is refused at start with a reason (until 1b: not runnable yet; from 1b, in a build without the `stock` feature: naming the feature); an unknown value is refused naming the providers.
- AC-3: `scripts/check-mode-branches.py` allows `"serverless.node.coordination"` and `feature = "stock"` only in `crates/node/src/profile/mod.rs`, and fails on a planted use elsewhere.
- AC-4: the `coordination` seam is a bootstrap seam read under `OSS_NODE_COORDINATION`, which `names.tsv` maps to `serverless.node.coordination`; it offers `serverless` and, from 1b in a `stock` build, `stock`.
- AC-5: against a recorded or scripted stock manager, a `stock` node sends its join to a seed host, answers validate-join, applies a published full state and the diffs after it, and its applied state equals the manager's at each version.
- AC-6: in a rig of three Java 3.10.0 nodes with k-NN and ISM and no transport TLS (the stock rig of the test-rig slice), a `stock` Rust node joins, applies 1,000 publications, follows a manager failover, and on stop leaves: the Java manager's `GET _cat/nodes` lists it after join, and no longer within 15 s of its stop (disconnect, or the follower checks' 1 s x 3 with a 10 s timeout); `GET _cat/shards` never places a shard on it; after the failover and after the 1,000th publication its applied state's version and UUID equal the manager's.
- AC-7: a published state carrying a custom the decoder refuses makes the node refuse validate-join with the custom's name; it does not join.
- AC-8: a `stock` node makes zero object-store requests and starts no serverless thread (asserted by the node's request meter and its thread names).
- AC-9: in the rig, `GET _cat/nodes`, `GET _nodes/stats` and `GET _stats` through a Java node answer with no node failure while the Rust node is a member.
- AC-10: an unsupported nodes-level action or metric gets a named failure, never a hang (each answered within the Java's request timeout); a `PUT _ingest/pipeline` through a Java node still succeeds while the member is in the cluster.
- AC-11: moved to M2 (ADR 0218, amended 2026-12-25): `GET _cluster/state` on the Rust node equals the Java manager's after normalising node-local fields; `_cluster/health` and `_cat/nodes` match the Java answers for the same state. In M1 the applied state is checked against the manager's by version and state UUID (AC-6).
- AC-12: a `serverless` node's transport action table and handshake are unchanged: it registers no stock coordination action, and a stock action sent to it gets the unknown-action error it got before.
- AC-13: the handshake refuses a peer at any version other than 3.10.0, with the version named.
- AC-14: a cluster with remote cluster-state publication on (every node naming both remote repositories) is refused at join validation with that reason; one node without them, and the join is validated.
- AC-15: transport TLS is not offered in M1: a TLS client hello to the member is dropped at once, never answered or left waiting, and a TLS record read in either direction is refused with a reason naming TLS.

## Test plan

- AC-1, AC-8: the existing suite and the no-stock step; a test that boots a `stock` node with a counting store and asserts no request and no thread named for a serverless loop.
- AC-2, AC-4: unit tests of the seam over the node's settings.
- AC-12: a test listing a serverless node's registered actions against a pinned list.
- AC-13 to AC-15: in-process handshake tests with a planted older version, a remote-publication state and a TLS client hello.
- AC-3: planted violations in `selftest-checks.py`.
- AC-5, AC-7: in-process tests with `oss-stock-coordination`'s scripted manager over real transport sockets; a planted refused custom.
- AC-6, AC-9: a stock-rig test, ignored by default (needs the 3.10.0 tarball by hash), run in the slice's evidence.
- AC-10: a Java node's nodes-level request for an action the member does not serve, answered with an error within the timeout.

## S3 request budget

Serverless: unchanged. Stock member: zero requests of any kind.

## Switch

`serverless.node.coordination` (node setting, Bootstrap scope), default `serverless`; the `stock` Cargo feature, off by default. Neither changes until M2.

## Risks

- Transport TLS: most production stock clusters require it through the security plugin, which also checks the node certificate against `plugins.security.nodes_dn` and adds its own transport headers. M1 joins only clusters without transport TLS (the ADR's phase-1 criterion is amended to match); TLS, `nodes_dn` and the headers are a slice of their own before M2.
- Remote cluster-state publication must be off on the stock cluster (the follower has no remote publish handler); a cluster with it on is refused at join with that reason.
- Term not persisted: a restarted member rejoins as new, which stock allows for a non-voting node.
- The stock manager's handshake names the node's version; the Rust node announces 3.10.0 and is refused by a cluster at any other version.
