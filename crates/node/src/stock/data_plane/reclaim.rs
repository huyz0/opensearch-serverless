//! Reclaiming a deleted `hybrid` index's bucket storage
//! (`docs/specs/stock-index-delete`, AC-2): Java owns the delete, and
//! members are left the bytes. One member files the reclaim: the one with
//! the lowest node id among the members the applied state lists, so every
//! member agrees from the same state with no request. It files an intent
//! when an index marked `hybrid` in the last state it saw is gone from the
//! next one and tombstoned in its graveyard, due a delay after the
//! tombstone's time: long enough for a writer that missed the delete to
//! stop (follower lag, publication and a lease lifetime). When the intent
//! falls due the member removes the shard heads still naming the uuid,
//! purges each shard's storage (segments, commit register, landing
//! records) and deletes the intent. Settings records stay: a snapshot taken
//! before the delete still names its record, and a restore of it reads the
//! record back.
//!
//! Requests: a filed delete is one conditional PUT. Nothing is listed on
//! a timer: the designated member lists the intents once when it becomes
//! designated, and again only when one it knows of falls due, so a cluster
//! with no deletes makes no reclaim request. A purge's LISTs scale with the
//! bytes removed. A failed drain waits longer each time, up to six hours,
//! on a thread of its own, never on the data plane's.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, ByteRange, MAX_LIST_KEYS, SliceSource};
use oss_cluster::LeaseClock;
use oss_cluster::heads::HeadRegisters;
use oss_meta::{MetaError, ShardPins, purge_shards};
use oss_stock_cluster_state::ClusterState;

use super::super::catalog::marker::{RECORD_KEY, Storage, marked};
use super::closed::Applied;
use super::deleted::{deleted, tombstone_millis};
use super::reclaim_intent::{Intent, MAX_BODY, PREFIX, valid_record};
pub(crate) use super::reclaim_when::{Drained, delay_millis, designated, earliest, retry_millis};

/// A `hybrid` index as the last state showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Marked {
    name: String,
    shards: u32,
    record: Option<String>,
}

/// When the designated member next drains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    /// Not looked since it became designated: list once.
    Unknown,
    /// No intent known.
    Nothing,
    /// The earliest intent falls due then.
    At(i64),
}

/// When the designated member drains, kept under one lock so a drain's end,
/// an intent filed meanwhile and a loss of designation never overwrite each
/// other.
#[derive(Debug)]
struct Schedule {
    next: Next,
    /// The earliest due time filed since the running drain started.
    filed: Option<i64>,
    /// Bumped each time the member is not designated: a drain that started
    /// before leaves `Next::Unknown`, so the member lists again once it is
    /// designated again.
    epoch: u64,
    /// Drains in a row that failed.
    failures: u32,
    /// Whether this member walked the missed deletes since it became
    /// designated.
    walked: bool,
    /// The watermark as last read or written.
    mark: Option<missed::Mark>,
    /// The newest tombstone time every delete up to which is filed: by
    /// this member's walk, or by `saw` on a state while designated. The
    /// watermark never moves past it.
    covered: Option<i64>,
}

/// Where a member's reclaim reads and writes.
pub(crate) struct Stores {
    /// The object store.
    pub(crate) store: Arc<dyn BlobStore>,
    /// The shards' commit registers when not in the object store.
    pub(crate) shard_registers: Option<Arc<dyn StateStore>>,
    /// The shard heads.
    pub(crate) heads: HeadRegisters,
    /// The cluster's base path.
    pub(crate) base: String,
}

/// One member's reclaim of deleted `hybrid` indices.
pub(crate) struct Reclaim {
    local: String,
    stores: Stores,
    clock: Arc<dyn LeaseClock>,
    ttl_millis: i64,
    applied: Applied,
    seen: Mutex<HashMap<String, Marked>>,
    schedule: Mutex<Schedule>,
    draining: Arc<AtomicBool>,
}

impl Reclaim {
    /// The reclaim of member `local` (its stock node id) over `stores`,
    /// with its leases' lifetime and clock, reading the applied state.
    pub(crate) fn new(
        local: &str,
        stores: Stores,
        (clock, ttl_millis): (Arc<dyn LeaseClock>, i64),
        applied: Applied,
    ) -> Self {
        Self {
            // ALLOC: the node id, once.
            local: local.to_owned(),
            stores,
            clock,
            ttl_millis,
            applied,
            seen: Mutex::default(),
            schedule: Mutex::new(Schedule {
                next: Next::Unknown,
                filed: None,
                epoch: 0,
                failures: 0,
                walked: false,
                mark: None,
                covered: None,
            }),
            draining: Arc::default(),
        }
    }

    /// Notes `state`: files an intent for each `hybrid` index the last
    /// state held that this one deleted, when this member is designated.
    pub(crate) fn saw(&self, state: &ClusterState) {
        let now = marked_indices(state);
        let before = std::mem::replace(&mut *lock(&self.seen), now);
        if !designated(state, &self.local) {
            let mut schedule = lock(&self.schedule);
            schedule.next = Next::Unknown;
            schedule.epoch = schedule.epoch.wrapping_add(1);
            (schedule.walked, schedule.mark, schedule.covered) = (false, None, None);
            return;
        }
        let delay = delay_millis(state, self.ttl_millis);
        for (uuid, index) in before {
            // Deleted means tombstoned, so the tombstone's time is there.
            let at = match tombstone_millis(state, &uuid) {
                Some(at) if deleted(state, &uuid) => at,
                _ => continue,
            };
            let intent = Intent {
                due: at.saturating_add(delay),
                uuid,
                name: index.name,
                shards: index.shards,
                records: index.record.into_iter().collect(),
            };
            if !self.file(&intent) {
                self.lost_filing();
                return;
            }
        }
        let newest = missed::newest_tombstone(state);
        let mut schedule = lock(&self.schedule);
        schedule.covered = schedule.covered.map(|c| c.max(newest));
    }

    /// A filing failed: the watermark stays where it is until a walk from
    /// it files the delete again.
    fn lost_filing(&self) {
        let mut schedule = lock(&self.schedule);
        schedule.next = Next::Unknown;
        schedule.epoch = schedule.epoch.wrapping_add(1);
        (schedule.walked, schedule.covered) = (false, None);
    }

    /// Writes `intent` unless it is there, and notes when it falls due;
    /// `false` when the write failed.
    fn file(&self, intent: &Intent) -> bool {
        let Some(key) = intent.key(&self.stores.base) else {
            return true;
        };
        let body = intent.body();
        let mut buf = [0u8; 1024];
        match self.stores.store.create_if_absent(
            &key,
            &mut SliceSource::new(body.as_bytes()),
            &mut buf,
        ) {
            Ok(_) => {
                oss_obs::info!(
                    "stock reclaim filed",
                    index = intent.name.as_str(),
                    index_uuid = intent.uuid.as_str(),
                    due_millis = intent.due
                );
                let mut schedule = lock(&self.schedule);
                schedule.filed = Some(earliest(schedule.filed, intent.due));
                schedule.next = match schedule.next {
                    Next::At(at) => Next::At(at.min(intent.due)),
                    Next::Nothing => Next::At(intent.due),
                    Next::Unknown => Next::Unknown,
                };
                true
            }
            // Not filed: the watermark holds, and a walk files it again.
            Err(e) => {
                oss_obs::warn!(
                    "stock reclaim not filed",
                    index = intent.name.as_str(),
                    why = &e.to_string()
                );
                false
            }
        }
    }

    /// Starts a drain when one is due on the designated member: no request
    /// otherwise. The drain runs on its own thread.
    pub(crate) fn tidy(self: &Arc<Self>) {
        let Some(state) = (self.applied)() else {
            return;
        };
        if !designated(&state, &self.local) {
            return;
        }
        let now = self.clock.now_millis();
        let mut schedule = lock(&self.schedule);
        let due = match schedule.next {
            Next::Unknown => true,
            Next::Nothing => false,
            Next::At(at) => at <= now,
        };
        if !due || self.draining.swap(true, Ordering::AcqRel) {
            return;
        }
        schedule.filed = None;
        let (epoch, walk) = (schedule.epoch, !schedule.walked);
        drop(schedule);
        let me = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            // ALLOC: one thread name, a drain.
            .name("stock-reclaim".to_owned())
            .spawn(move || {
                let (drained, walked) = me.pass(&state, walk, me.clock.now_millis());
                me.settle(epoch, drained, walked);
                me.draining.store(false, Ordering::Release);
            });
        if let Err(e) = spawned {
            self.draining.store(false, Ordering::Release);
            oss_obs::warn!("stock reclaim thread not started", why = &e.to_string());
        }
    }

    /// Sets when the next drain runs from what the drain that started at
    /// `epoch` found: an intent filed meanwhile is kept, the earlier wins,
    /// and a member that stopped being designated meanwhile lists again.
    fn settle(&self, epoch: u64, drained: Drained, walked: bool) {
        let mut schedule = lock(&self.schedule);
        let filed = schedule.filed.take();
        if schedule.epoch != epoch {
            schedule.next = Next::Unknown;
            return;
        }
        schedule.walked |= walked;
        let drained = match drained {
            Drained::Next(next) => {
                schedule.failures = 0;
                next
            }
            Drained::Failed(at_least) => {
                let wait = retry_millis(schedule.failures);
                schedule.failures = schedule.failures.saturating_add(1);
                let retry = self.clock.now_millis().saturating_add(wait);
                Next::At(at_least.map_or(retry, |at| at.min(retry)))
            }
        };
        schedule.next = match (filed, drained) {
            (Some(a), Next::At(b)) => Next::At(a.min(b)),
            (Some(a), _) => Next::At(a),
            (None, drained) => drained,
        };
    }

    /// Lists the intents, reclaims those due at `now`, and answers when the
    /// next falls due, or that one failed.
    fn drain(&self, now: i64) -> Drained {
        // ALLOC: the prefix, once a drain.
        let prefix = format!("{}{PREFIX}", self.stores.base);
        // ALLOC: one page of keys, at most MAX_LIST_KEYS.
        let mut keys: Vec<String> = Vec::with_capacity(MAX_LIST_KEYS);
        let mut after: Option<String> = None;
        let mut failed = false;
        loop {
            keys.clear();
            // A drain runs when the designated member takes over and when an
            // intent it filed falls due, never on a timer.
            // LIST: the reclaim intents, one a drain and one a thousand more.
            let page = match self.stores.store.list_prefix(
                &prefix,
                after.as_deref(),
                MAX_LIST_KEYS,
                // ALLOC: one key a listed intent, bounded by the page.
                &mut |key, _| keys.push(key.to_owned()),
            ) {
                Ok(page) => page,
                Err(e) => {
                    oss_obs::warn!("stock reclaim list failed", why = &e.to_string());
                    return Drained::Failed(None);
                }
            };
            for key in &keys {
                let Some((due, _)) = super::reclaim_intent::due_of(&self.stores.base, key) else {
                    continue;
                };
                if due > now {
                    // Keys sort by due time: the rest are later.
                    return if failed {
                        Drained::Failed(Some(due))
                    } else {
                        Drained::Next(Next::At(due))
                    };
                }
                if let Err(why) = self.reclaim(key) {
                    oss_obs::warn!("stock reclaim failed", key = key.as_str(), why = &why);
                    failed = true;
                }
            }
            after = keys.pop().filter(|_| page.truncated);
            if after.is_none() {
                return if failed {
                    Drained::Failed(None)
                } else {
                    Drained::Next(Next::Nothing)
                };
            }
        }
    }

    /// Reclaims the intent under `key` and deletes it. The state is read
    /// again for each: an index restored meanwhile under the uuid is live.
    fn reclaim(&self, key: &str) -> Result<(), String> {
        let Some(read) = self.read(key)? else {
            return Ok(());
        };
        let intent = read.and_then(|body| Intent::parse(&self.stores.base, key, &body));
        let Some(intent) = intent else {
            // Left for an operator: a later build may read it.
            oss_obs::warn!("stock reclaim intent unreadable, left", key = key);
            return Ok(());
        };
        let Some(state) = (self.applied)() else {
            return Err("no applied state".to_owned());
        };
        if live(&state, &intent.uuid) {
            // Never purge an index the state holds: the intent was wrong.
            oss_obs::warn!(
                "stock reclaim intent names a live index, dropped",
                index_uuid = intent.uuid.as_str()
            );
            return self.stores.store.delete(key).map_err(|e| e.to_string());
        }
        let s = &self.stores;
        // Heads first: a writer that missed the delete and still holds one
        // is cut off before its files go. A dropped copy keeps its head, so
        // finding them is the usual case.
        let heads = s
            .heads
            .delete_all_of(&intent.name, intent.shards, &intent.uuid)
            .map_err(|e| e.to_string())?;
        let purged = purge_shards(
            (s.store.as_ref(), s.shard_registers.as_deref()),
            &s.base,
            &Unpinned,
            &intent.name,
            &intent.uuid,
            intent.shards,
        )
        .map_err(|e| e.to_string())?;
        if purged.failed > 0 {
            return Err(format!("{} shards not cleared", purged.failed));
        }
        s.store.delete(key).map_err(|e| e.to_string())?;
        oss_obs::info!(
            "stock reclaim done",
            index = intent.name.as_str(),
            index_uuid = intent.uuid.as_str(),
            shards = intent.shards,
            heads = heads
        );
        Ok(())
    }

    /// The body under `key`: `None` once gone, `Some(None)` past its bound.
    fn read(&self, key: &str) -> Result<Option<Option<String>>, String> {
        // ALLOC: one body, at most MAX_BODY.
        let mut body = Vec::with_capacity(MAX_BODY);
        let mut buf = [0u8; 1024];
        let mut over = false;
        let read = self
            .stores
            .store
            .get(key, ByteRange::Full, &mut buf, &mut |chunk: &[u8]| {
                if body.len().saturating_add(chunk.len()) > MAX_BODY {
                    over = true;
                    return Err(oss_blob::BlobError::Stream(
                        "a reclaim intent past its bound",
                    ));
                }
                body.extend_from_slice(chunk);
                Ok(())
            });
        match read {
            Ok(_) => Ok(Some(Some(String::from_utf8_lossy(&body).into_owned()))),
            Err(oss_blob::BlobError::NotFound) => Ok(None),
            Err(_) if over => Ok(Some(None)),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// No pins: a stock member serves no point in time or shallow snapshot of
/// a `hybrid` index, and Java refuses to delete an index a snapshot is
/// copying.
struct Unpinned;

impl ShardPins for Unpinned {
    fn pinned(&self, _: &str, _: &str, _: u32) -> Result<Vec<u32>, MetaError> {
        Ok(Vec::new())
    }
}

/// The `hybrid` indices `state` holds, by uuid.
fn marked_indices(state: &ClusterState) -> HashMap<String, Marked> {
    let mut out = HashMap::new();
    for (name, index) in state.metadata.indices.iter() {
        match marked(&index.settings) {
            Ok(Some(Storage::Hybrid)) => {}
            Ok(_) => continue,
            Err(why) => {
                // Never opened by a member either: nothing to reclaim.
                oss_obs::warn!(
                    "stock reclaim skips a bad marker",
                    index = name.as_str(),
                    why = &why.to_string()
                );
                continue;
            }
        }
        let (Some(uuid), Some(shards)) = (
            index.settings.get("index.uuid"),
            index
                .settings
                .get("index.number_of_shards")
                .and_then(|n| n.parse().ok()),
        ) else {
            continue;
        };
        out.insert(
            // ALLOC: one entry a hybrid index, once a state.
            uuid.to_owned(),
            Marked {
                name: name.clone(),
                shards,
                record: index
                    .settings
                    .get(RECORD_KEY)
                    .filter(|r| valid_record(r))
                    .map(str::to_owned),
            },
        );
    }
    out
}

/// Whether `state` holds an index with `uuid`.
fn live(state: &ClusterState, uuid: &str) -> bool {
    state
        .metadata
        .indices
        .iter()
        .any(|(_, index)| index.settings.get("index.uuid") == Some(uuid))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[path = "reclaim_missed.rs"]
mod missed;

#[cfg(test)]
#[path = "reclaim_tests.rs"]
mod tests;
