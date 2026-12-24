# Stock engine core: translog and sequence numbers

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), phase 3 (the stock engine's durability plug: a per-shard translog plus sequence numbers). Slice F of the parallel stock-mode slices: the pure parts, with no Lucene and no node wiring.

## Change

A new crate, `oss-stock-engine` (layer 3, stock family: core dependencies only). This slice ports `org.opensearch.index.translog` at 3.10.0: the checkpoint and generation-header formats, operation framing (index, delete, no-op), generations, sync, roll, `trimOperations`, `trimUnreferencedReaders` with the deletion policy, recovery from `translog.ckp`, and snapshots. Its second slice ports `org.opensearch.index.seqno`: `LocalCheckpointTracker` (with `CountedBitSet`), `RetentionLease(s)` with their transport encoding, and `ReplicationTracker` (local and global checkpoints, in-sync and tracked copies, relocation handoff, retention and peer-recovery leases). The tracker is sans-IO: where Java blocks in `markAllocationIdAsInSync` it answers pending and a later local-checkpoint update completes it, and where Java calls back to sync leases it returns the set to sync.

Not changed: every existing crate. Nothing depends on the new crate; oss-node will, only under its `stock` feature, in the stock-mode integration. Not ported: the remote-store translog (`RemoteFsTranslog`, its footer is read past, never written, as by a local translog), retention by age and retention locks, `TruncateTranslogAction` (the CLI tool); in the tracker, remote-store, segment-replication and search-only copies, persisting leases to their state file (`retention-leases-N.st`), and `PrimaryContext`'s transport encoding (it carries a routing table, whose codec belongs to the cluster-state crate), so a relocation between a Java and a Rust primary waits for the wiring.

## Acceptance criteria

- AC-1: Translog directories written by stock OpenSearch 3.10.0 (one generation of every operation kind; several generations over two terms with trimmed and re-written sequence numbers and a trimmed-away first file) read back operation for operation, and file for file, as Java's own dump of them reads.
- AC-2: The same steps run through the Rust translog write files byte-identical to Java's, every file of both directories.
- AC-3: A translog only Rust wrote (four generations, three terms, 300 operations, trims) reads in Java (`TranslogFixtures dump`) exactly as it reads in Rust, and Rust still writes those bytes.
- AC-4: A torn tail (a whole operation and half of another past the checkpoint's offset) is never read: the directory reads as without it, in Java and in Rust. A checkpoint with a flipped bit, and an operation with a flipped bit inside the checkpoint's range, are refused as corruption, as Java refuses them.
- AC-5: For every point at which a disk write fails during a workload of adds, syncs, rolls, a term change and trims, and a power loss after it (clean or tearing the last write), the translog reopens and holds every operation a sync acknowledged (above the safe commit once trimmed) and none it was never given; a failed write closes the translog.
- AC-6: Java's recovery rules hold: a missing generation, another translog's UUID, a commit checkpoint that disagrees, a term below a recovered one, and an operation of a newer term than its generation's header are refused; a next generation never baked into `translog.ckp` is deleted when the commit checkpoint exists.
- AC-7: Java's translog rules hold: an operation of a newer term than the open generation's is refused; an empty generation of the same term is not rolled; `trimOperations` only trims older terms and only downwards; `trimUnreferencedReaders` deletes only generations below both the safe commit and the deletion policy, after moving the minimum generation; a full-range snapshot missing a sequence number fails.
- AC-8: Every sync reports each sequence number it made durable exactly once, the syncs a roll, a trim, a snapshot or a read make included (Java's persisted-sequence-number consumer); any failure in the middle of a roll or trim closes the translog, not only a disk error.
- AC-9: `LocalCheckpointTracker` advances its processed and persisted checkpoints over every consecutive mark, whatever the order marks arrive in, drops a bit set once the checkpoint passes it, allocates one set for an isolated high sequence number, and refuses a checkpoint or max below -1, as `LocalCheckpointTrackerTests` checks.
- AC-10: Retention leases read from the bytes stock OpenSearch 3.10.0 writes for them (`RetentionLeases.writeTo`) and write those bytes back; the constructors refuse what Java's refuse (empty id or source, negative numbers, term below 1, a repeated id); `supersedes` orders by term then version.
- AC-11: `ReplicationTracker` keeps the global checkpoint at the least local checkpoint of the in-sync copies, held while any in-sync copy has none or a copy waits to turn in sync; applies only newer cluster states, adding and dropping copies as Java does in primary and replica mode; hands a primary context to a relocation target; and Java's `invariant()` holds after every step of the ported `ReplicationTrackerTests` cases.
- AC-12: Retention leases on the tracker add, renew (never backwards), clone, remove and expire as `ReplicationTrackerRetentionLeaseTests` and `PeerRecoveryRetentionLeaseExpiryTests` check: a current copy's peer-recovery lease never expires, a gone copy's waits for the period while copies start, and expires at once when all started or when it retains more than a file copy would; peer-recovery leases are created for a sole primary and for tracked copies, and renewed before half the period.

## Test plan

- AC-1 to AC-3: `tests/translog_java.rs` against `tests/fixtures/translog/` (recorded by `TranslogFixtures.java` on the 3.10.0 distribution's jars; recipe in its README). It fails first on any byte or reading difference: an endianness slip in the checkpoint, a delete written without its 3.9 routing field, a reading order that is not newest generation first.
- AC-4: the `torn-tail`, `damaged-checkpoint` and `damaged-operation` fixtures in the same test, plus unit tests that flip every bit of a checkpoint, a header and an operation frame.
- AC-5: `tests/translog_crash.rs` over a fault-injecting in-memory disk. Seen red by writing the checkpoint before fsyncing the operations, and by deleting a generation before syncing the moved minimum.
- AC-6 to AC-8: `tests/translog_behaviour.rs` and `tests/translog_edges.rs`, from `LocalTranslogTests`, and the deletion-policy unit tests from `TranslogDeletionPolicyTests`.
- AC-9 to AC-12: unit tests beside each `seqno` module, ported from the Java tests named; AC-10 against `tests/fixtures/seqno/retention-leases.java.txt`, recorded by `RetentionLeaseFixtures.java`. Java's concurrent and blocking tests become shuffled single-threaded orders and pending in-sync marks.

## S3 request budget

Unchanged: no object-store request. The translog writes only to local disk, and nothing in a serverless build compiles this crate.

## Switch

None in this slice: the crate is unreachable until oss-node's `stock` feature (off by default) wires it, and the mode is chosen by the node setting `serverless.node.coordination` (ADR 0218).

## Risks

- A later 3.x changes the format: each supported version gets its own fixtures, recorded the same way.
- Java asserts some checkpoint invariants that Rust refuses: a Java-written file always satisfies them, so the stricter read refuses only damaged files.
- Bounded memory: an operation is read whole, bounded by its generation's synced length (Java's `int`); the writer's buffer is bounded by the buffer size plus one operation.
