//! The drain's real seams: this node's confirm activity, its holdings
//! record, and the held shards' indices read from the store (a descriptor
//! and a commit register a look, nothing else, no LIST).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::holdings::{Holdings, HoldingsError};
use oss_cluster::routing::UnitLayout;
use oss_format::{CommitManifest, IndexRecord, ShardRef, check_holding_name, is_restoring};
use oss_meta::DescriptorStore;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{Commits, Look, Quiet, Record, Waiting};
use crate::copy_confirm::Activity;

/// The largest descriptor or commit register a look reads: one buffer a
/// look, the descriptor's read first, then the register's.
const LOOK_BUFFER: usize = 1 << 20;

impl Quiet for Activity {
    fn quiet_for(&self) -> Option<Duration> {
        Activity::quiet_for(self)
    }
}

/// This process's holdings record.
pub struct HoldingsRecord(pub Arc<Holdings>);

impl Record for HoldingsRecord {
    fn reconcile(&self, released: &[String]) -> bool {
        // ALLOC: one borrowed name a shard let go, once a drain.
        let names: Vec<&str> = released
            .iter()
            .map(String::as_str)
            // Held names were checked when held; one the record cannot
            // hold is not in it.
            .filter(|name| check_holding_name(name).is_ok())
            .collect();
        match self.0.apply(&[], &names) {
            Ok(()) => true,
            // Another process owns the record now: nothing to remove here.
            Err(HoldingsError::Fenced) => true,
            // Asking again cannot clear these: a name left in the record
            // only says this node may hold it, which is safe.
            Err(
                e @ (HoldingsError::Corrupt(_) | HoldingsError::Full | HoldingsError::Refused(_)),
            ) => {
                eprintln!("drain: the holdings record keeps names it could drop: {e}");
                true
            }
            Err(e) => {
                eprintln!("drain: the holdings record not reconciled, trying again: {e}");
                false
            }
        }
    }
}

/// The held shards' indices in the store under `base`.
pub struct DrainCommits {
    descriptors: DescriptorStore,
    store: Arc<dyn BlobStore>,
    base: String,
    /// Each index's own copy count, by uuid, as its last look read it.
    copies: Mutex<HashMap<String, usize>>,
}

impl DrainCommits {
    /// Reads `descriptors` and the commit registers in `store` under `base`.
    #[must_use]
    pub fn new(descriptors: DescriptorStore, store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            descriptors,
            store,
            // ALLOC: once a drain, the deployment's base.
            base: base.to_owned(),
            copies: Mutex::default(),
        }
    }

    /// The copy count index `uuid` set, as its last look read it.
    #[must_use]
    pub fn copies_of(&self, uuid: &str) -> Option<usize> {
        let copies = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        copies.get(uuid).copied()
    }

    /// Notes the count the descriptor of `uuid` sets, or that it sets none.
    fn note(&self, uuid: &str, count: Option<usize>) {
        let mut copies = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        match count {
            // ALLOC: one entry an index held, at most the shards held.
            Some(n) => drop(copies.insert(uuid.to_owned(), n)),
            None => drop(copies.remove(uuid)),
        }
    }

    /// The shard's commit read through `buf`, the descriptor already
    /// checked.
    fn commit(&self, at: &ShardRef<'_>, buf: &mut [u8]) -> Look {
        let Ok(key) = at.manifest_key(&self.base) else {
            return Look::Wait(Waiting::Error);
        };
        let read = match self.store.read_register(&key, buf) {
            Ok(Some(read)) => read,
            // The descriptor names the shard and its register is gone.
            Ok(None) => return Look::Gone,
            Err(_) => return Look::Wait(Waiting::Error),
        };
        let Ok(manifest) = CommitManifest::parse(buf.get(..read.len).unwrap_or_default()) else {
            return Look::Wait(Waiting::Error);
        };
        // ALLOC: one extent a file of the commit, at most manifest::MAX_FILES.
        let mut files = Vec::with_capacity(manifest.files().len());
        for file in manifest.files() {
            let (Ok((key, offset)), Some(len)) = (
                at.blob_key(&self.base, &file.name, &file.location),
                file.length,
            ) else {
                return Look::Wait(Waiting::Error);
            };
            files.push(CopyFile { key, offset, len });
        }
        files.sort_unstable();
        files.dedup();
        Look::Commit {
            term: manifest.term,
            generation: read.generation,
            files: files.into(),
        }
    }
}

impl Commits for DrainCommits {
    fn look(&self, index: &str, uuid: &str, shard: u32) -> Look {
        // ALLOC: one buffer a look, LOOK_BUFFER; a drain's background
        // threads, at most its shards at once.
        let mut buf = vec![0u8; LOOK_BUFFER];
        let record = match self.descriptors.get(index, &mut buf) {
            Ok(Some(record)) => record,
            // No index by that name, a tombstone or an alias.
            Ok(None) => return Look::Gone,
            Err(_) => return Look::Wait(Waiting::Error),
        };
        if let Some(early) = standing(&record, uuid, shard) {
            return early;
        }
        self.note(
            uuid,
            crate::descriptor_routes::index_min_copies(record.settings),
        );
        self.commit(&ShardRef { index, uuid, shard }, &mut buf)
    }
}

/// What the descriptor alone says of shard `shard` of index `uuid`: `None`
/// when its commit decides.
fn standing(record: &IndexRecord<'_>, uuid: &str, shard: u32) -> Option<Look> {
    if record.uuid != uuid {
        // The name now stands for another index.
        return Some(Look::Gone);
    }
    if record.bucket.is_some() {
        return Some(Look::Wait(Waiting::Bucket));
    }
    let present = match record.unit_layout {
        None => shard < record.number_of_shards,
        Some(bytes) => match UnitLayout::parse(bytes) {
            // A layout this node cannot read says nothing of the shard.
            Err(_) => return Some(Look::Wait(Waiting::Error)),
            // A live unit, or a half of a split under way: a half is
            // published, copies gated, before the layout makes it live.
            Ok(layout) => {
                layout.units().iter().any(|u| u.id == shard)
                    || layout
                        .pending()
                        .is_some_and(|s| s.left.id == shard || s.right.id == shard)
            }
        },
    };
    if !present {
        return Some(Look::Gone);
    }
    is_restoring(record.settings).then_some(Look::Wait(Waiting::Restoring))
}
