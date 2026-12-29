# Stock shards on a Rust node: copies found again after a restart

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a Rust member holding stock shards can be restarted, or rejoin after a node-left, and the manager finds its copies again, as it finds a Java node's. Until now the member answered every stock shard "held nowhere", so a primary only it held stayed unassigned (a red index) after any restart.

## Change

- `crates/node/src/stock/stock_shards/shard_state.rs`: a copy's shard state file in Java's format (`ShardStateMetadata` in `MetadataStateFormat` at 3.10.0): Lucene's codec header `state` version 1, the content type (SMILE, the only one Java reads back), the SMILE document `{"primary","index_uuid","allocation_id":{"id"}}` in Java's field order, and Lucene's footer. Written as the next generation `_state/state-<n>.st` through a synced temporary file and a rename, the directory synced, older generations removed (`writeAndCleanup`); an unchanged state is not written again. The newest generation is read back; one that does not read is an error.
- `crates/node/src/stock/stock_shards/on_disk.rs`:
  - **Written** when a primary opens, when a replica's (or relocation target's) recovery starts, and when a copy is promoted, as Java's `persistMetadata` writes it on a routing change. A state not written fails the open, the recovery or the promotion.
  - **Started answer** (`TransportNodesListGatewayStartedShards`): the state's allocation id and primary flag, for this incarnation of the index only. A copy not held open here, replica or primary, whose last commit does not open carries why (`Store.tryOpenIndex`), since the manager may choose any in-sync copy as the primary; a state that does not read carries why and names no copy.
  - **Store listing** (`TransportNodesListShardStoreMetadata`): the last commit's files, user data and document count, read under the copy's lock when it is held so no commit moves under it. A commit that does not read lists nothing. Peer recovery leases are listed empty until the retention lease slice.
- `crates/node/src/stock/data_plane/gateway.rs`: an index the state does not mark is answered from the stock copies on disk (`OnDisk`), when the member holds stock shards; a marked index is answered as before. The store listing of a marked index stays empty.

Not changed: a copy relocating keeps no relocation id in its state (Java writes it; the manager reads only the id); Java's segment replication checkpoint is not answered (document replication only).

## Acceptance criteria

- AC-1: Java's recorded state file reads, and the state written for the same copy equals Java's bytes but for the SMILE header's flags byte.
- AC-2: Each state written is the next generation and removes the older ones and a crash's temporary file, keeping other files; an unchanged state writes nothing; a newest file that does not read, or is past 64 KiB, is an error naming it; a missing or malformed field is refused by name.
- AC-3: A primary opened, closed, and asked by a new member over the same disk is answered with its allocation id, primary, and no exception; its listing holds the commit's files, history uuid and document count; another uuid of the index name is held nowhere.
- AC-4: A primary whose index directory has no commit is answered with "no segments* file", and a replica whose recovery wrote no file with why; a state that does not read is answered with "failed to load started shards" and no allocation id; neither lists files.
- AC-5: A replica's recovery writes its state, not primary, before it starts; a promotion, through the member's engine, writes primary before it takes the term.
- AC-6: A state that cannot be written fails a primary's open and a replica's recovery.
- AC-7: The gateway answers an unmarked index from the disk, a marked one as before, and lists from the disk only an unmarked index known under the shard's uuid.
- AC-8: On the stock rig, a Rust member killed with SIGKILL and started again over the same disk gets its 0-replica primary back with every acknowledged write, and a Rust replica killed while its primary took writes comes back in sync holding every write (`rig_restart.py`).

## Test plan

AC-1, AC-2: `shard_state_tests.rs` (the byte comparison catches a field order or framing change). AC-3 to AC-6: `on_disk_tests.rs`, `promotion_tests.rs`. AC-7: `gateway_tests.rs`. AC-8: `rig_restart.py` against `rig.py up --nodes 2`; without the gateway answer the primary case stays unassigned.

## S3 request budget

Unchanged: stock copies live on the member's local disk; the bucket is not touched.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: without it a restarted member loses its copies.

## Risks

- A state left from an earlier incarnation of the index name: answered only when its uuid matches the shard's.
- The listing reads every file's footer under the copy's lock, so a shard's writes wait for that read (a few reads a segment; the manager asks only for an unassigned replica). Reading under a commit hold instead is a follow-up.
- Copies written before this change have no state file: after the upgrade's first restart they are held nowhere, as before. The setting is off by default, so no such copy is expected in use.
- The store listing names no peer recovery leases yet, so the replica allocator sees no operation-based match; it still allocates, with a file-based recovery. The retention lease slice adds them.
