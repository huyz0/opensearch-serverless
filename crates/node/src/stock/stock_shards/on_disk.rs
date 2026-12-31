//! What this member's disk holds of a stock shard, for the gateway
//! allocator, and the shard state each copy held here writes there.
//!
//! A copy's state file names its allocation id and whether it was a
//! primary (`shard_state`); it is written when the copy is opened as a
//! primary, when its recovery starts, and when it is promoted, as Java's
//! `IndexShard.persistMetadata` writes it on each change of the copy's
//! routing. After a restart or a rejoin the manager asks every data node
//! for it (`TransportNodesListGatewayStartedShards`): a copy not held open
//! here, replica or primary, is answered with why its last commit does not
//! open when it does not (`Store.tryOpenIndex`), since the manager may
//! choose any in-sync copy as the primary and prefers one that opens.
//! The store listing is the last commit's files
//! (`TransportNodesListShardStoreMetadata`), read under the copy's lock
//! when it is held, so no commit moves under it; a commit that does not
//! read lists nothing, as Java's. A copy held here lists its peer-recovery
//! retention leases with it, which the allocator matches a replica's
//! node against to choose a no-op recovery
//! (`TransportNodesListShardStoreMetadataHelper`); a copy only on disk
//! lists none, as Java's.

use std::path::Path;

use lucene_store::FsDirectory;
use oss_stock_engine::recovery::metadata::last_commit_metadata;
use oss_stock_engine::seqno::PEER_RECOVERY_RETENTION_LEASE_SOURCE;
use oss_stock_wire::exception::WireException;
use oss_stock_wire::gateway::{GatewayStartedShard, StoreFilesMetadata};
use oss_stock_wire::shard::ShardId;

use super::super::data_plane::OnDisk;
use super::super::shard_actions::refuse;
use super::lease_state;
use super::shard_state::{self, ShardState};
use super::shards::{StockShards, lock};
use super::slot::paths;

/// Why a copy's last commit does not open, as the manager is told.
fn not_openable(dir: &Path) -> Option<String> {
    let (index, _) = paths(dir);
    match last_commit_metadata(&FsDirectory::open(&index)) {
        Ok(Some(_)) => None,
        // ALLOC: one message a copy that does not open.
        Ok(None) => Some(format!("no segments* file found in {}", index.display())),
        Err(e) => Some(e.to_string()),
    }
}

impl StockShards {
    /// Writes the state of the copy of `shard` held here: `allocation_id`,
    /// and whether it is a primary.
    ///
    /// # Errors
    ///
    /// The disk, in words.
    pub(super) fn persist(
        &self,
        shard: &ShardId,
        (allocation_id, primary): (&str, bool),
    ) -> Result<(), String> {
        let state = ShardState {
            primary,
            // ALLOC: the index uuid and allocation id, once a copy's
            // routing changed.
            index_uuid: shard.index.uuid.clone(),
            allocation_id: Some(allocation_id.to_owned()),
        };
        let dir = self.dir(shard);
        shard_state::write(&dir, &state).map_err(|e| {
            // ALLOC: one message a state not written.
            format!(
                "the shard state at [{}] was not written: {e}",
                dir.display()
            )
        })
    }

    /// The state the copy of `shard` on this member's disk wrote, if it is
    /// of this incarnation of the index.
    fn state_of(&self, shard: &ShardId) -> std::io::Result<Option<ShardState>> {
        Ok(shard_state::read(&self.dir(shard))?.filter(|s| s.index_uuid == shard.index.uuid))
    }
}

impl OnDisk for StockShards {
    fn started(&self, shard: &ShardId) -> Option<GatewayStartedShard> {
        let state = match self.state_of(shard) {
            Ok(state) => state?,
            Err(e) => {
                // ALLOC: one message a state that does not read.
                let why = refuse::illegal_state(format!("failed to load started shards: {e}"));
                return Some(GatewayStartedShard {
                    store_exception: Some(WireException::new(why)),
                    ..GatewayStartedShard::default()
                });
            }
        };
        let open_here = self.slot(shard).is_some();
        let store_exception = (!open_here)
            .then(|| not_openable(&self.dir(shard)))
            .flatten()
            .map(|why| WireException::new(refuse::illegal_state(why)));
        Some(GatewayStartedShard {
            allocation_id: state.allocation_id,
            primary: state.primary,
            store_exception,
            checkpoint: None,
        })
    }

    fn listing(&self, shard: &ShardId) -> Option<StoreFilesMetadata> {
        self.state_of(shard).ok()??;
        let slot = self.slot(shard);
        let held = slot.as_ref().map(|s| lock(s));
        let (index, _) = paths(&self.dir(shard));
        let snapshot = last_commit_metadata(&FsDirectory::open(&index)).ok()??;
        // An open copy lists its peer-recovery leases: a primary's
        // tracker's, a replica's synced ones; one not open lists none.
        let leases = held
            .map(|held| {
                let set = held
                    .group
                    .as_ref()
                    .map_or(held.leases.current(), |g| g.leases());
                set.leases()
                    .iter()
                    .filter(|l| l.source() == PEER_RECOVERY_RETENTION_LEASE_SOURCE)
                    .map(lease_state::to_wire)
                    // ALLOC: one lease a copy of the shard, once a listing.
                    .collect()
            })
            .unwrap_or_default();
        Some(StoreFilesMetadata {
            // ALLOC: the shard id, once a listing.
            shard: shard.clone(),
            snapshot,
            leases,
        })
    }
}

impl super::slot::Slot {
    /// The bytes of the copy's files on disk, index and translog.
    pub(super) fn bytes(&self) -> u64 {
        fn walk(path: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(path) else {
                return 0;
            };
            entries
                .filter_map(Result::ok)
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => walk(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .fold(0, u64::saturating_add)
        }
        walk(self.dir())
    }
}

#[cfg(test)]
#[path = "on_disk_tests.rs"]
mod tests;
