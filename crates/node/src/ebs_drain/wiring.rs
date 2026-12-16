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
                oss_obs::warn!(
                    "drain: the holdings record keeps names it could drop",
                    why = &e.to_string()
                );
                true
            }
            Err(e) => {
                oss_obs::warn!(
                    "drain: the holdings record not reconciled, trying again",
                    why = &e.to_string()
                );
                false
            }
        }
    }
}

/// What [`DrainCommits::looks`] found of the held shards.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Looks {
    /// Shards whose index is gone.
    pub gone: Vec<String>,
    /// Shards whose index could not be read: kept, looked up again.
    pub failed: Vec<String>,
    /// Shards held with no index name, never looked up.
    pub unnamed: usize,
}

/// The most indices a walk's descriptor cache keeps; past it, a look reads
/// the descriptor again.
const MAX_CACHED: usize = 4_096;

/// What a look needs of an index's descriptor, owned so a walk can keep it.
#[derive(Debug)]
struct Desc {
    uuid: String,
    bucket: bool,
    number_of_shards: u32,
    layout: Option<Box<[u8]>>,
    restoring: bool,
    copies: Option<usize>,
    node_left: Option<u64>,
    /// Whether the index is on node disks.
    on_disks: bool,
}

impl Desc {
    fn of(record: &IndexRecord<'_>) -> Self {
        Self {
            // ALLOC: one descriptor's facts a look, or an index a walk caches.
            uuid: record.uuid.to_string(),
            bucket: record.bucket.is_some(),
            number_of_shards: record.number_of_shards,
            // ALLOC: as above, the layout's bytes.
            layout: record.unit_layout.map(Box::from),
            restoring: is_restoring(record.settings),
            copies: crate::descriptor_routes::index_min_copies(record),
            node_left: crate::descriptor_routes::index_node_left_delayed_millis(record.settings),
            on_disks: oss_format::on_node_disks(record),
        }
    }
}

/// An index's descriptor as cached: `None` when there is no such index.
type Cached = Option<Arc<Desc>>;

/// The held shards' indices in the store under `base`.
pub struct DrainCommits {
    descriptors: DescriptorStore,
    store: Arc<dyn BlobStore>,
    base: String,
    /// Each index's own copy count, by uuid, as its last look read it.
    copies: Mutex<HashMap<String, usize>>,
    /// Descriptors read since [`Self::forget`], by index name, when
    /// caching (a repair walk); a drain reads each look's afresh.
    cache: Option<Mutex<HashMap<String, Cached>>>,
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
            cache: None,
        }
    }

    /// These reads, keeping each index's descriptor until [`Self::forget`]:
    /// a repair walk reads one descriptor an index
    /// (docs/specs/ebs-repair-walk, AC-8).
    #[must_use]
    pub fn caching(mut self) -> Self {
        self.cache = Some(Mutex::default());
        self
    }

    /// Drops the descriptors kept: the next look of each index reads it.
    pub fn forget(&self) {
        if let Some(cache) = &self.cache {
            cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
        }
    }

    /// The copy count index `uuid` set, as its last look read it.
    #[must_use]
    pub fn copies_of(&self, uuid: &str) -> Option<usize> {
        let copies = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        copies.get(uuid).copied()
    }

    /// Index `index`'s own `index.unassigned.node_left.delayed_timeout`,
    /// milliseconds (`None` when unset), and whether it is on node disks:
    /// `(None, false)` when the index is gone. One descriptor read, none
    /// when cached.
    ///
    /// # Errors
    ///
    /// The read failed.
    pub fn index_facts(&self, index: &str) -> Result<(Option<u64>, bool), String> {
        // ALLOC: one buffer a read, LOOK_BUFFER; once an index a repair walks.
        let mut buf = vec![0u8; LOOK_BUFFER];
        Ok(self
            .descriptor(index, &mut buf)?
            .map_or((None, false), |d| (d.node_left, d.on_disks)))
    }

    /// Whether index `index` of uuid `uuid` is on node disks: `None` when
    /// no index by that name has that uuid (gone, or not seen yet). One
    /// descriptor read, none when cached.
    ///
    /// # Errors
    ///
    /// The read failed.
    pub fn on_disks(&self, index: &str, uuid: &str) -> Result<Option<bool>, String> {
        // ALLOC: one buffer a read, LOOK_BUFFER; once a bad file scrubbed.
        let mut buf = vec![0u8; LOOK_BUFFER];
        Ok(self
            .descriptor(index, &mut buf)?
            .filter(|d| d.uuid == uuid)
            .map(|d| d.on_disks))
    }

    /// Of `held` (shards with their index names), the ones whose index is
    /// gone: no index by that name (absent, tombstoned, an alias), another
    /// uuid, or the shard not in its layout (a split's halves count as in
    /// it); and the ones whose index could not be read. One descriptor read
    /// an index; a shard without a name, a bucket or a restore is kept
    /// (docs/specs/ebs-repair-walk W5, docs/specs/ebs-node-gc).
    #[must_use]
    pub fn looks(&self, held: &[(String, Option<Arc<str>>)]) -> Looks {
        // ALLOC: one buffer, LOOK_BUFFER, a look-up pass.
        let mut buf = vec![0u8; LOOK_BUFFER];
        // ALLOC: one entry an index looked up, at most the indexes held.
        let mut read: HashMap<&str, Option<Cached>> = HashMap::new();
        let mut looks = Looks::default();
        for (shard, index) in held {
            let Some(index) = index.as_deref() else {
                looks.unnamed = looks.unnamed.saturating_add(1);
                continue;
            };
            let Some((uuid, number)) = super::split_shard(shard) else {
                continue;
            };
            let desc = read
                .entry(index)
                .or_insert_with(|| self.descriptor(index, &mut buf).ok());
            match desc {
                // ALLOC: one name a shard whose read failed, at most the shards held.
                None => looks.failed.push(shard.clone()),
                // ALLOC: one name a shard gone, at most the shards held.
                Some(None) => looks.gone.push(shard.clone()),
                Some(Some(desc)) if standing(desc, uuid, number) == Some(Look::Gone) => {
                    // ALLOC: as above.
                    looks.gone.push(shard.clone());
                }
                Some(Some(_)) => {}
            }
        }
        looks
    }

    /// Index `index`'s descriptor, from the cache or read through `buf`.
    fn descriptor(&self, index: &str, buf: &mut [u8]) -> Result<Cached, String> {
        if let Some(cache) = &self.cache {
            let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(found) = cache.get(index) {
                return Ok(found.clone());
            }
        }
        let found = match self.descriptors.get(index, buf) {
            // ALLOC: one descriptor's facts a read.
            Ok(Some(record)) => Some(Arc::new(Desc::of(&record))),
            // No index by that name, a tombstone or an alias.
            Ok(None) => None,
            Err(e) => return Err(e.to_string()),
        };
        if let Some(cache) = &self.cache {
            let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if cache.len() < MAX_CACHED {
                // ALLOC: one entry an index, at most MAX_CACHED.
                cache.insert(index.to_owned(), found.clone());
            }
        }
        Ok(found)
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
    fn commit(&self, (at, on_disks): (&ShardRef<'_>, bool), buf: &mut [u8]) -> Look {
        let Ok(key) = at.manifest_key(&self.base) else {
            return Look::Wait(Waiting::Error);
        };
        let read = match self.store.read_register(&key, buf) {
            Ok(Some(read)) => read,
            // The descriptor names the shard and nothing is published yet:
            // a writer's first commit is gated over the absent generation,
            // so sets kept there must still be asked of others.
            Ok(None) => {
                return Look::Commit {
                    term: 0,
                    generation: oss_blob::register::ABSENT_GENERATION,
                    files: Arc::from(Vec::new()),
                    on_disks: on_disks.then(|| Arc::from(Vec::new())),
                };
            }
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
        // The holders the gate confirmed, then the writer: the nodes a
        // holder asked copies from.
        let on_disks = on_disks.then(|| {
            manifest
                .holders
                .iter()
                .chain(manifest.writer.iter())
                // ALLOC: at most MAX_HOLDERS and the writer's id.
                .map(|id| id.to_string())
                .collect::<Vec<String>>()
                .into()
        });
        Look::Commit {
            term: manifest.term,
            generation: read.generation,
            files: files.into(),
            on_disks,
        }
    }
}

impl Commits for DrainCommits {
    fn look(&self, index: &str, uuid: &str, shard: u32) -> Look {
        // ALLOC: one buffer a look, LOOK_BUFFER; a drain's background
        // threads, at most its shards at once.
        let mut buf = vec![0u8; LOOK_BUFFER];
        let desc = match self.descriptor(index, &mut buf) {
            Ok(Some(desc)) => desc,
            Ok(None) => return Look::Gone,
            Err(_) => return Look::Wait(Waiting::Error),
        };
        if let Some(early) = standing(&desc, uuid, shard) {
            return early;
        }
        self.note(uuid, desc.copies);
        self.commit((&ShardRef { index, uuid, shard }, desc.on_disks), &mut buf)
    }
}

/// What the descriptor alone says of shard `shard` of index `uuid`: `None`
/// when its commit decides.
fn standing(record: &Desc, uuid: &str, shard: u32) -> Option<Look> {
    if record.uuid != uuid {
        // The name now stands for another index.
        return Some(Look::Gone);
    }
    if record.bucket {
        return Some(Look::Wait(Waiting::Bucket));
    }
    let present = match record.layout.as_deref() {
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
    record.restoring.then_some(Look::Wait(Waiting::Restoring))
}
