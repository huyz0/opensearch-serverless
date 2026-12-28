# Stock cluster manager, slice 1: the voting rules and pre-voting

## Serves

Phase 6 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) (M5), shaped by [ADR 0225](../../adr/0225-a-rust-node-stands-for-stock-cluster-manager.md): the rules a cluster-manager-eligible node keeps, before any of them runs in a node.

## Change

A new crate `oss-stock-manager` (layer 4, stock family), sans-IO, ported from 3.10.0's `org.opensearch.cluster.coordination`:

- `VoteCollection` and `has_quorum`: one vote per eligible node by id, quorum as more than half of a configuration.
- `ElectionStrategy` with the stock default.
- `CoordinationState` over a `PersistedState`: start-join, join votes and the election, client values, publish requests, publish responses and the commit, `setInitialState`; the term is persisted before a join is returned and the accepted state before a publish response; a failed write is an error, never an answer.
- `PersistedState` with `InMemoryPersistedState`, and committing (the accepted configuration becomes committed, a known cluster UUID becomes committed).
- Pre-voting: `PreVoteRequest` and `PreVoteResponse` at wire 3.10.0, the answer (`PreVoteAnswerer`) and a candidate's round (`PreVotingRound`).

Not changed: anything outside the new crate, the workspace's member and dependency lists, the layer table and the docs. Not built (slice 1): a durable persisted state, the election scheduler, candidate and leader, publication, checkers, wiring into `oss-node`. Remote cluster state is not ported.

Slice 2 adds `DiskPersistedState`: the persisted state on the node's local disk, through a host `Files` trait (bounded read, durable write, remove, list) so the crate stays sans-IO. It keeps what 3.10.0's `LucenePersistedState` keeps, the term and the last accepted state's version, UUID and metadata in the Java's gateway form (no transient settings, no hashes of consistent settings), never routing or nodes, plus the node id, written at first open so a restarted node is the same voter. The cluster name comes from the node, never the disk. Writes are incremental within a term: an index's metadata is written only at a version not yet on disk, under a name carrying the accepted term, then one manifest names them all; a new term writes every index again, as the Java's full write on a term change does; a term change writes the manifest alone. Every file carries a magic, its wire version and a CRC-32; the manifest is written last, so a crash leaves the old manifest or the new one, each with its files. The host's real files (fsync of the file and directory) come with the wiring into `oss-node`.

## Acceptance criteria

- AC-1: the pre-vote request (with and without a parent task) and response decode from bytes 3.10.0 wrote to the expected value and encode back to the same bytes; the refusal of a pre-vote while a leader is known, and a node's text in it, equal the Java's.
- AC-2: every rule of `CoordinationStateTests` at 3.10.0 that does not concern remote state holds, with the Java's rejection wording: initial state, start-join, joins (term, restart, target, fresher voter, initial configuration), elections needing both configurations, client values, publish requests, publish responses and commits, vote collections.
- AC-3: a seeded run of `CoordinationStateTestCluster.runRandomly` (1 to 5 nodes, restarts, role changes) keeps every node's invariant and ends with one publisher per term and one state per term and version, over 40 seeds as the Java runs it (4 terms) and 61 seeds of up to 200 terms with a rival candidate in half the terms and delivered messages dropped, which must commit in at least 150 terms in all; with start-join accepting an equal term both fail, and with an election won on any one vote the rival runs fail.
- AC-4: the pre-vote answer and round follow `PreVoteCollectorTests`: answered while a candidate and to the leader itself, refused to others while a leader is known (the unhealthy-node refusal is the host's and not tested here); the round starts the election once on a quorum, ignores fresher answers, counts older terms, starts nothing once closed, and never counts an ineligible node.
- AC-5: the crate depends only on stock and core crates at lower layers (`scripts/check-layering.py`), and its line coverage is at least 95%.
- AC-6: a write that fails is an error and nothing moves: no join after a failed term write, no publish response after a failed accept, no committed state after a failed commit write; and a bootstrap state not of term 0 and the last accepted version with both configurations set is refused.
- AC-7: the disk state starts empty (term 0, version 0, unknown cluster UUID) with a node id drawn once and kept across a restart before any write; after a restart it has the same term, version, UUID, gateway-form metadata (templates and customs kept, transient settings and hashes dropped) and node id, under the cluster name it is opened with; a term change is one file write; an accepted state writes only its indices at a new version plus the manifest, before and after a restart; a new accepted term writes an index again even at the same version; an index dropped or moved leaves no old file; an index file a crash left unnamed is removed at open.
- AC-8: a manifest or index file with a flipped bit, torn, missing, over the read limit, of another wire version, or holding another index is refused at open, as is a custom the registry cannot read; a write that fails, or a file over the limit, is an error that leaves the term and state as they were and refuses every later write until reopened, and a reopen after a crash between an index file and the manifest finds the old state and no orphan; a failed cleanup after the manifest is not an error; a coordination state over the disk state refuses a second vote in a term after a restart.

## Test plan

- AC-1: `tests/it/wire.rs` against `tests/fixtures/messages.txt` (`ManagerRecordings.java`).
- AC-2: `tests/it/state.rs`. AC-3: `tests/it/safety.rs`. AC-4: `tests/it/prevote.rs`.
- AC-5: `scripts/tree-checks.sh`, `scripts/coverage.sh`.
- AC-6: `tests/it/edges.rs`.
- AC-7: `tests/it/disk.rs`. AC-8: `tests/it/disk_faults.rs` and the coordination test in `tests/it/disk.rs`.
