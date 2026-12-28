# Zen2 follower (stock-cluster mode, slice C)

## Serves

Phase 1 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node that is never cluster-manager-eligible joins a stock cluster, takes the Java manager's published states and answers its checks. The new crate is `oss-stock-coordination` (layer 2, stock family).

## Change

A sans-IO port of 3.10.0's `org.opensearch.cluster.coordination` and `org.opensearch.discovery`, the follower's side only:

- Codecs for every message a follower sends or answers: `Join`, `JoinRequest`, `StartJoinRequest`, `PeersRequest`, `PeersResponse`, the `BytesTransportRequest` of a publication or join validation (deflate, then a full/diff flag), `PublishResponse`, `PublishWithJoinResponse`, `ApplyCommitRequest`, `FollowerCheckRequest`, `LeaderCheckRequest`, and the exceptions it answers with.
- `Follower`: `PeerFinder` (seed and last-manager probes, peers requests, the active manager found), joining (with its vote when it has one, de-duplicated while in flight), the two-phase publication (accept, then commit applied before it is answered), the cluster-UUID and term/version rules, the follower-check answers, the `LeaderChecker`, start-join and join validation.
- The stock settings it reads: `discovery.find_peers_interval`, `discovery.request_peers_timeout`, `cluster.fault_detection.{leader,follower}_check.{interval,timeout,retry_count}`, with the Java's defaults and bounds.
- A cluster state is opaque bytes; the `Applier` trait reads it (slice A's model implements it in the node).

Not changed: anything outside the new crate. Not built: the manager's side (elections, pre-votes, quorums, sending follower checks, the lag detector), remote publication (`publish_remote_state`), a persisted term across restarts, and wiring into `oss-node` (the stock-mode work's phase 1).

The host contract, documented on `Effect` and `Applier`: the host answers every call it was asked to send (a join has no deadline; a dropped connection fails the calls to that node), closes a connection discovery releases unless it still uses it, wraps a refusal in a `RemoteTransportException` as `OutboundHandler.sendErrorResponse` does, applies the state committed at the term and version named (the applier keeps it, whatever is accepted after), runs the join validators (`JoinTaskExecutor`'s node and index version checks) in the applier, and sets the largest state from its memory budget.

Precondition on the cluster: remote cluster-state publication is off. A manager that publishes remote state to every node once all support it would fail every publication to this node, which then gets removed as lagging.

## Acceptance criteria

- AC-1: every action name equals the 3.10.0 constant, and every message decodes from bytes 3.10.0's own classes wrote (`tests/fixtures/messages.txt`) to the expected value and encodes back to the same bytes.
- AC-2: a Java-written publication (full and diff) and join validation (compressed and plain) inflate to the state's own Java-written bytes; a payload past the bound is refused; truncated or damaged messages are errors, never panics.
- AC-3: in the simulation, a follower started with seed addresses joins the scripted manager and applies its state, which names it; a stream of publications is applied once each, in order.
- AC-4: after the manager crashes, the follower follows the new manager's term, whether the new manager publishes to it or the follower has to find and join it.
- AC-5: a partition (connections dropped, or packets lost) gets the follower removed by the manager and makes the follower a candidate; once healed it rejoins and applies the latest state.
- AC-6: a publication of an older term, or of an old version in the current term, is refused with the Java's message and changes nothing applied.
- AC-7: losing the manager silently is detected after `retry_count` timeouts plus the intervals between, for the leader check on the follower and the follower check on the manager, for the defaults and for other values of `cluster.fault_detection.*`; a dropped connection fails the manager at once, a refused check at the next check.
- AC-8: a state the follower cannot read refuses the join with the unreadable part named, and the follower stays a candidate; a diff without its base is refused as an incompatible version and the full state follows.
- AC-9: the simulation is deterministic: a seed replays the same trace.
- AC-10: the stock settings parse with the Java's defaults, units and bounds, and refuse what the Java refuses.
- AC-11: the host contract holds: a committed state is applied as committed though a later publication was accepted first; a dropped connection fails the calls to that node, a pending join included; following a manager releases the connections discovery opened; the first publication of a higher term runs the join validators before the term moves; a state past the host's limit is refused.

## Test plan

- AC-1, AC-2: `tests/it/wire.rs`. A field out of order, a node written with or without its attributes in the wrong place, or a wrong flag fails byte equality.
- AC-3 to AC-9: `tests/it/sim/`, each scenario over 24 seeds; `tests/it/follower.rs` for the handlers the scenarios do not reach. The scripted manager validates a join with its state before the joiner is added, and diffs from the state it published before, as the Java does; it does not run the lag detector or track the highest term a join names.
- AC-10: the unit tests in `src/settings.rs`.
- AC-11: `tests/it/contract.rs`, each test seen red with its rule removed. Planted bugs seen red before review: accepting a publication of another term, failing the leader one check late, never reporting the active manager, refusing follower checks while a join is in flight, ignoring a disconnect answer to a leader check.

## S3 request budget

None: the crate makes no object-store request, and nothing in a serverless build uses it.

## Switch

None at this slice: the crate is not wired into any node. The stock-mode thread wires it behind the `stock` Cargo feature and `serverless.node.coordination: stock`.

## Risks

- **A state model that reads differently from the Java** shows here only through the `Applier`; slice A's fixtures hold that model to Java bytes.
- **Behaviour the scripted manager does not exercise**: the scripted manager is written from the Java source, not run from it. A run against real 3.10.0 nodes (slice G's rig) is the check that remains; the wiring slice runs it.
- **A term not persisted**: a restarted Rust follower starts at term 0 and is moved up by the first publication or follower check, which the Java accepts; a node holding a vote across a restart is a manager's concern. (Later: a cluster-manager-eligible member persists them through its `Applier`, spec `docs/specs/stock-manager`, slice 3b-i.)
