# Stock shards on a Rust node: a primary's lease syncs

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a stock primary on a Rust member renews, expires, persists and syncs its retention leases as Java's primary does every thirty seconds (`IndexShard.syncRetentionLeases`), so that its copies' peer-recovery leases stay live, a follower's lease expires on time, the copies hold the primary's set, and its lease file holds the set it last synced (a primary reopened here starts from that file, as the previous change made it). Until now a Rust primary never renewed or expired a lease, never wrote its lease file and sent none to its copies.

## Change

- `crates/node/src/stock/stock_shards/lease_sync.rs`: one pass for a shard, under a primary permit as Java's `runUnderPrimaryPermit`: bring the tracker to the committed cluster state, create the copies' missing peer-recovery leases once (`createMissingPeerRecoveryRetentionLeases`, which Java runs on activation; here on the first pass, only while the tracker has not all), renew them (`renewPeerRecoveryRetentionLeases`), drop the expired ones (`getRetentionLeases(true)`, the safe commit's local checkpoint and live docs as Java's `SafeCommitInfo`), persist the set on the primary, then send it to every copy: `RetentionLeaseSyncAction` when a lease was created or dropped (a copy refusing it is failed and marked stale, as a write), `RetentionLeaseBackgroundSyncAction` otherwise (a refusal fails nothing). Both wait for no active shards, as Java's.
- `upkeep.rs`: the shard upkeep queues a lease sync for a leading primary (in primary mode, not handing off or relocated) every thirty seconds, beside its checkpoint sync; the sync thread is now `stock-shard-sync` and carries both.
- The tracker reads `index.soft_deletes.retention_lease.period` and `index.recovery.file_based_threshold` from the index settings (`ReplicationTracker::update_settings`), defaults where unset or bad.
- `oss-stock-engine`: `ReplicationTracker::update_settings` and `LocalShard::safe_commit_local_checkpoint`.

## Acceptance criteria

- AC-1: An index's lease period and file-based threshold reach the tracker; unset or bad values keep Java's defaults; a shorter period set later expires leases sooner.
- AC-2: A pass on a primary with nothing created or dropped persists the set on the primary and background-syncs it; the copy takes and persists it; a copy refusing it is not failed.
- AC-3: A pass that drops an expired lease writes the new set to the copies; a copy refusing that write is reported failed and stale.
- AC-4: A primary missing a copy's peer-recovery lease creates it once and writes it; the next pass is a background sync.
- AC-5: A copy not leading, or a primary handing off, syncs nothing and is owed no lease sync; a primary alone persists its set and sends nothing; a primary's leases are owed a sync again one interval after one ran; the upkeep threads send it.
- AC-6: The safe commit's local checkpoint moves once the global checkpoint covers a newer commit.
- AC-7: On the stock rig, a primary on the member with a short lease period renews its replica's lease and the Java replica's set moves to newer versions with no write (`rig_leases.py`, case `rust-primary`). The build before this change fails it.

## Test plan

AC-1 to AC-4: `lease_sync_tests.rs`; AC-1 also `replication_leases_tests.rs` in `oss-stock-engine`. AC-5: `lease_sync_tests.rs`, `upkeep_tests.rs`. AC-6: `tests/engine_periodic.rs`. AC-7: `rig_leases.py` against `rig.py up --nodes 2`.

## S3 request budget

Unchanged: stock copies and their state files are on the member's local disk; syncs are transport messages between nodes.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: Java always syncs.

## Risks

- A pass writes the lease file only when the set's version moved: a renewal (once a lease is half its period old, or behind its copy's global checkpoint) or a lease created or dropped, as Java's `persistRetentionLeases` skips a set already persisted. An idle primary writes it about once every six hours by default.
- One thread carries every primary's checkpoint and lease syncs: a copy that does not answer holds the others up to thirty seconds a sync.
- A missing lease whose write fails is synced in the background on the next pass, where Java tries no more; the safe commit's document count is the copy's live documents now, not the commit's own count (Java's), so after deletes a gone copy's lease may expire sooner.
- The first pass runs at once after a primary starts leading, where Java's waits one interval and requires the copy started.
- The interval is Java's fixed thirty seconds: `index.soft_deletes.retention_lease.sync_interval` is a test-only setting in 3.10.0.
- The recovery source creating and dropping a recovering copy's lease is the next change; until then the tracker's missing-lease pass creates it on the next sync.
