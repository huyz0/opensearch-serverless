//! Reclaiming a deleted `hybrid` index's bucket storage
//! (`docs/specs/stock-index-delete`, AC-2): Java owns the delete, and
//! members are left the bytes. One member files the reclaim: the one with
//! the lowest node id among the members the applied state lists, so every
//! member agrees from the same state with no request. It files an intent
//! when an index marked `hybrid` in the last state it saw is gone from the
//! next one and tombstoned in its graveyard, due a delay after the
//! tombstone's time: long enough for a writer that missed the delete to
//! stop (follower lag, publication and a lease lifetime). When the intent
//! falls due the member purges each shard's storage (segments, commit
//! register, landing records), removes the shard heads still naming the
//! uuid and the settings records no live index names, and deletes the
//! intent.
//!
//! Requests: a filed delete is one conditional PUT. Nothing is listed on
//! a timer: the designated member lists the intents once when it becomes
//! designated, and again only when one it knows of falls due, so a cluster
//! with no deletes makes no reclaim request. A purge's LISTs scale with the
//! bytes removed. The drain runs on a thread of its own, never on the data
//! plane's.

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
use super::super::placement::STORAGE_PREFIX;
use super::closed::Applied;
use super::deleted::{deleted, tombstone_millis};
use super::reclaim_intent::{Intent, MAX_BODY, PREFIX, record_key, valid_record};

/// A stock follower's lag timeout and the manager's publication timeout,
/// with Java's defaults: a member that missed the delete stops writing
/// within their sum.
const FOLLOWER_LAG: (&str, i64) = ("cluster.follower_lag.timeout", 90_000);
const PUBLISH: (&str, i64) = ("cluster.publish.timeout", 30_000);
/// Slack on top, for clocks and a publish pass already under way.
const MARGIN_MILLIS: i64 = 60_000;
/// How long a drain that failed waits before it lists again.
const RETRY_MILLIS: i64 = 60_000;

/// A `hybrid` index as the last state showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Marked {
    name: String,
    shards: u32,
    record: Option<String>,
}

/// When the designated member next drains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Not looked since it became designated: list once.
    Unknown,
    /// No intent known.
    Nothing,
    /// The earliest intent falls due then.
    At(i64),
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
    next: Mutex<Next>,
    /// The earliest due time filed since the running drain started.
    filed: Mutex<Option<i64>>,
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
            next: Mutex::new(Next::Unknown),
            filed: Mutex::default(),
            draining: Arc::default(),
        }
    }

    /// Notes `state`: files an intent for each `hybrid` index the last
    /// state held that this one deleted, when this member is designated.
    pub(crate) fn saw(&self, state: &ClusterState) {
        let now = marked_indices(state);
        let before = std::mem::replace(&mut *lock(&self.seen), now);
        if !designated(state, &self.local) {
            *lock(&self.next) = Next::Unknown;
            return;
        }
        let delay = delay_millis(state, self.ttl_millis);
        for (uuid, index) in before {
            if !deleted(state, &uuid) {
                continue;
            }
            let at = tombstone_millis(state, &uuid).unwrap_or_else(|| self.clock.now_millis());
            let intent = Intent {
                due: at.saturating_add(delay),
                uuid,
                name: index.name,
                shards: index.shards,
                records: index.record.into_iter().collect(),
            };
            self.file(&intent);
        }
    }

    /// Writes `intent` unless it is there, and notes when it falls due.
    fn file(&self, intent: &Intent) {
        let Some(key) = intent.key(&self.stores.base) else {
            return;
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
                let mut filed = lock(&self.filed);
                *filed = Some(filed.map_or(intent.due, |at| at.min(intent.due)));
                drop(filed);
                let mut next = lock(&self.next);
                *next = match *next {
                    Next::At(at) => Next::At(at.min(intent.due)),
                    Next::Nothing => Next::At(intent.due),
                    Next::Unknown => Next::Unknown,
                };
            }
            // Not filed: the next designated member's look finds no intent,
            // and the delete is left to the missed-delete pass.
            Err(e) => oss_obs::warn!(
                "stock reclaim not filed",
                index = intent.name.as_str(),
                why = &e.to_string()
            ),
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
        let due = match *lock(&self.next) {
            Next::Unknown => true,
            Next::Nothing => false,
            Next::At(at) => at <= now,
        };
        if !due || self.draining.swap(true, Ordering::AcqRel) {
            return;
        }
        *lock(&self.filed) = None;
        let me = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            // ALLOC: one thread name, a drain.
            .name("stock-reclaim".to_owned())
            .spawn(move || {
                let drained = me.drain(&state, me.clock.now_millis());
                // An intent filed while the drain ran is kept: the earlier wins.
                let filed = lock(&me.filed).take();
                *lock(&me.next) = match (filed, drained) {
                    (Some(a), Next::At(b)) => Next::At(a.min(b)),
                    (Some(a), _) => Next::At(a),
                    (None, drained) => drained,
                };
                me.draining.store(false, Ordering::Release);
            });
        if let Err(e) = spawned {
            self.draining.store(false, Ordering::Release);
            oss_obs::warn!("stock reclaim thread not started", why = &e.to_string());
        }
    }

    /// Lists the intents, reclaims those due at `now`, and answers when the
    /// next falls due. A failure waits [`RETRY_MILLIS`].
    fn drain(&self, state: &ClusterState, now: i64) -> Next {
        let retry = Next::At(now.saturating_add(RETRY_MILLIS));
        // ALLOC: the prefix, once a drain.
        let prefix = format!("{}{PREFIX}", self.stores.base);
        // ALLOC: one page of keys, at most MAX_LIST_KEYS.
        let mut keys: Vec<String> = Vec::with_capacity(MAX_LIST_KEYS);
        let mut after: Option<String> = None;
        let mut next = Next::Nothing;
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
                    return retry;
                }
            };
            for key in &keys {
                let Some((due, _)) = super::reclaim_intent::due_of(&self.stores.base, key) else {
                    continue;
                };
                if due > now {
                    // Keys sort by due time: the rest are later.
                    return Next::At(due);
                }
                if let Err(why) = self.reclaim(state, key) {
                    oss_obs::warn!("stock reclaim failed", key = key.as_str(), why = &why);
                    next = retry;
                }
            }
            if !page.truncated {
                return next;
            }
            after = keys.pop();
            if after.is_none() {
                return next;
            }
        }
    }

    /// Reclaims the intent under `key` and deletes it.
    fn reclaim(&self, state: &ClusterState, key: &str) -> Result<(), String> {
        let Some(body) = self.read(key)? else {
            return Ok(());
        };
        let Some(intent) = Intent::parse(&self.stores.base, key, &body) else {
            oss_obs::warn!("stock reclaim intent unreadable, left", key = key);
            return Ok(());
        };
        if live(state, &intent.uuid) {
            // Never purge an index the state holds: the intent was wrong.
            oss_obs::warn!(
                "stock reclaim intent names a live index, dropped",
                index_uuid = intent.uuid.as_str()
            );
            return self.stores.store.delete(key).map_err(|e| e.to_string());
        }
        let s = &self.stores;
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
        s.heads
            .delete_all_of(&intent.name, intent.shards, &intent.uuid)
            .map_err(|e| e.to_string())?;
        let named = named_records(state);
        for record in intent
            .records
            .iter()
            .filter(|r| !named.contains(r.as_str()))
        {
            s.store
                .delete(&record_key(&s.base, record))
                .map_err(|e| e.to_string())?;
        }
        s.store.delete(key).map_err(|e| e.to_string())?;
        oss_obs::info!(
            "stock reclaim done",
            index = intent.name.as_str(),
            index_uuid = intent.uuid.as_str(),
            shards = intent.shards
        );
        Ok(())
    }

    /// The body under `key`, `None` once gone.
    fn read(&self, key: &str) -> Result<Option<String>, String> {
        // ALLOC: one body, at most MAX_BODY.
        let mut body = Vec::with_capacity(MAX_BODY);
        let mut buf = [0u8; 1024];
        let read = self
            .stores
            .store
            .get(key, ByteRange::Full, &mut buf, &mut |chunk: &[u8]| {
                if body.len().saturating_add(chunk.len()) > MAX_BODY {
                    return Err(oss_blob::BlobError::Stream(
                        "a reclaim intent past its bound",
                    ));
                }
                body.extend_from_slice(chunk);
                Ok(())
            });
        match read {
            Ok(_) => Ok(Some(String::from_utf8_lossy(&body).into_owned())),
            Err(oss_blob::BlobError::NotFound) => Ok(None),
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
        if !matches!(marked(&index.settings), Ok(Some(Storage::Hybrid))) {
            continue;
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

/// The settings records the live indices of `state` name.
fn named_records(state: &ClusterState) -> std::collections::HashSet<&str> {
    state
        .metadata
        .indices
        .iter()
        .filter_map(|(_, index)| index.settings.get(RECORD_KEY))
        .collect()
}

/// Whether `state` holds an index with `uuid`.
fn live(state: &ClusterState, uuid: &str) -> bool {
    state
        .metadata
        .indices
        .iter()
        .any(|(_, index)| index.settings.get("index.uuid") == Some(uuid))
}

/// Whether member `local` files and drains: the lowest node id among the
/// state's members (nodes announcing a storage attribute).
pub(crate) fn designated(state: &ClusterState, local: &str) -> bool {
    state
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| {
            n.attributes
                .iter()
                .any(|(key, _)| key.starts_with(STORAGE_PREFIX))
        })
        .map(|n| n.id.as_str())
        .min()
        == Some(local)
}

/// How long after a delete its storage is reclaimed: the follower lag and
/// publication timeouts `state` sets (persistent, then transient), a lease
/// lifetime and a margin.
pub(crate) fn delay_millis(state: &ClusterState, ttl_millis: i64) -> i64 {
    let setting = |(key, default): (&str, i64)| {
        let meta = &state.metadata;
        meta.transient_settings
            .get(key)
            .or_else(|| meta.persistent_settings.get(key))
            .and_then(super::refresh::time_value)
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(default)
    };
    setting(FOLLOWER_LAG)
        .saturating_add(setting(PUBLISH))
        .saturating_add(ttl_millis.max(0))
        .saturating_add(MARGIN_MILLIS)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "reclaim_tests.rs"]
mod tests;
