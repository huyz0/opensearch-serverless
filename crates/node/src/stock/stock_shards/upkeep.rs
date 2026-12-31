//! The upkeep of the stock copies held here between requests, as Java's
//! scheduled tasks keep a shard:
//!
//! - a flush once the translog since the last flush passed
//!   `index.translog.flush_threshold_size`, and a roll of an open
//!   generation past `index.translog.generation_threshold_size`
//!   (`IndexShard.afterWriteOperation`);
//! - a flush of a copy written nothing for five minutes
//!   (`IndexingMemoryController`, `indices.memory.shard_inactive_time`);
//! - a refresh, each `index.refresh_interval`, of a copy searched within
//!   `index.search.idle.after`, so searches seldom wait for one (a copy
//!   searched less is refreshed by its next search, as Java's search-idle
//!   shard is);
//! - on a primary, every thirty seconds (`index.global_checkpoint_sync.interval`), a global
//!   checkpoint sync once every operation is under the global checkpoint
//!   and a copy, or the primary's own translog, lags it
//!   (`IndexShard.maybeSyncGlobalCheckpoint`);
//! - on a primary, every thirty seconds, its retention leases renewed,
//!   expired, persisted and synced (`lease_sync`).
//!
//! One thread looks at every copy each second, under the copy's lock; a
//! sync's replica phases go to another, so a copy slow to answer holds up
//! no flush. Each pass reads only memory unless one of the above is due.

use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::EngineError;
use oss_stock_wire::shard::ShardId;

use super::super::data_plane::time_value;
use super::super::placement::UUID;
use super::lease_sync::SYNC_INTERVAL as LEASE_SYNC_INTERVAL;
use super::schema::{APPROXIMATE_THRESHOLD, faiss_build_threshold};
use super::search::{REFRESH_INTERVAL, refresh_every};
use super::shards::{StockShards, lock};
use super::slot::Slot;
use crate::byte_size::bytes;

/// How often the upkeep looks at every copy.
pub(super) const TICK: Duration = Duration::from_secs(1);
/// `indices.memory.shard_inactive_time`'s default, a static node setting
/// in Java: a copy written nothing for this long is flushed once.
pub(super) const SHARD_INACTIVE: Duration = Duration::from_secs(5 * 60);
/// The most primaries waiting for their sync to be sent; a sync that
/// finds the queue full waits for the next interval.
const SYNC_QUEUE: usize = 1_024;

/// `index.translog.flush_threshold_size` and its default, 512 MiB.
const FLUSH_THRESHOLD: (&str, u64) = ("index.translog.flush_threshold_size", 512 << 20);
/// `index.translog.generation_threshold_size` and its default, 64 MiB.
const GENERATION_THRESHOLD: (&str, u64) = ("index.translog.generation_threshold_size", 64 << 20);
/// `index.global_checkpoint_sync.interval`'s default, 30 seconds: Java
/// registers the setting only in its tests, so an index cannot set it.
const SYNC_INTERVAL: Duration = Duration::from_secs(30);
/// `index.search.idle.after` and its default, 30 seconds.
const SEARCH_IDLE: (&str, Duration) = ("index.search.idle.after", Duration::from_secs(30));

/// What the upkeep last saw of a copy.
#[derive(Debug, Default)]
pub(crate) struct Upkeep {
    /// The highest sequence number seen, once looked at.
    seen: Option<i64>,
    /// When a write was last seen, and whether the copy was flushed since
    /// it went idle (Java's `active` flag, cleared).
    last_write: Option<Instant>,
    /// When a primary last looked whether its copies need a sync.
    sync_checked: Option<Instant>,
    /// A sync is queued and not yet sent: no other is queued meanwhile.
    pub(super) sync_queued: bool,
    /// When a primary last queued its lease sync.
    lease_checked: Option<Instant>,
    /// A lease sync is queued and not yet run.
    pub(super) lease_queued: bool,
    /// When a search last read the copy.
    pub(super) searched: Option<Instant>,
}

/// An index's upkeep settings, from the applied state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Knobs {
    pub(super) flush_threshold: u64,
    pub(super) generation_threshold: u64,
    pub(super) sync_every: Duration,
    pub(super) search_idle: Duration,
    pub(super) refresh_every: Option<Duration>,
    /// `index.refresh_interval` is set on the index.
    pub(super) explicit_refresh: bool,
    /// `index.knn.advanced.approximate_threshold`, which a copy's writer
    /// follows as it changes; `None` when the index is not in the state.
    pub(super) faiss_build_threshold: Option<i32>,
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            flush_threshold: FLUSH_THRESHOLD.1,
            generation_threshold: GENERATION_THRESHOLD.1,
            sync_every: SYNC_INTERVAL,
            search_idle: SEARCH_IDLE.1,
            refresh_every: refresh_every(None),
            explicit_refresh: false,
            faiss_build_threshold: None,
        }
    }
}

/// `shard`'s index settings in `state`, each default when unset or
/// unreadable (Java refuses such a value when it is set).
pub(super) fn knobs(state: Option<&ClusterState>, shard: &ShardId) -> Knobs {
    let Some(settings) = state
        .and_then(|s| s.metadata.indices.get(&shard.index.name))
        .filter(|m| m.settings.get(UUID) == Some(shard.index.uuid.as_str()))
        .map(|m| &m.settings)
    else {
        return Knobs::default();
    };
    let size = |(key, default): (&str, u64)| {
        settings
            .get(key)
            .and_then(|v| bytes(key, v).ok())
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(default)
    };
    let time = |(key, default): (&str, Duration)| {
        settings.get(key).and_then(time_value).unwrap_or(default)
    };
    Knobs {
        flush_threshold: size(FLUSH_THRESHOLD),
        generation_threshold: size(GENERATION_THRESHOLD),
        sync_every: SYNC_INTERVAL,
        search_idle: time(SEARCH_IDLE),
        refresh_every: refresh_every(settings.get(REFRESH_INTERVAL)),
        explicit_refresh: settings.get(REFRESH_INTERVAL).is_some(),
        faiss_build_threshold: Some(faiss_build_threshold(settings.get(APPROXIMATE_THRESHOLD))),
    }
}

/// What a pass did to one copy, for the log and the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Tended {
    pub(super) flushed: bool,
    pub(super) rolled: bool,
    pub(super) refreshed: bool,
    /// A primary whose copies are owed a global checkpoint sync.
    pub(super) sync: bool,
    /// A primary owed its lease sync.
    pub(super) leases: bool,
}

/// A sync the sending thread runs for a primary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Owed {
    /// The global checkpoint sync.
    Checkpoint,
    /// The retention lease sync.
    Leases,
}

/// Starts the upkeep of `shards` and the thread sending its syncs; both
/// end once `shards` is dropped.
pub(super) fn start(shards: &Arc<StockShards>) {
    let (to_sync, syncs) = std::sync::mpsc::sync_channel(SYNC_QUEUE);
    let (tend, send) = (Arc::downgrade(shards), Arc::downgrade(shards));
    let started = std::thread::Builder::new()
        .name("stock-upkeep".to_owned())
        .spawn(move || run(&tend, &to_sync))
        .and_then(|_| {
            std::thread::Builder::new()
                .name("stock-shard-sync".to_owned())
                .spawn(move || send_syncs(&send, &syncs))
        });
    if let Err(e) = started {
        oss_obs::warn!(
            "stock shard upkeep did not start",
            why = e.to_string().as_str()
        );
    }
}

fn run(shards: &Weak<StockShards>, to_sync: &SyncSender<(ShardId, Owed)>) {
    loop {
        std::thread::sleep(TICK);
        let Some(shards) = shards.upgrade() else {
            return;
        };
        let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            shards.upkeep(Instant::now())
        }));
        let Ok(owed) = pass else {
            oss_obs::error!("a stock shard upkeep pass panicked");
            continue;
        };
        for owed in owed {
            // A full queue, or no sender, leaves the sync to a later pass:
            // the copy is unmarked so it is owed again.
            if let Err(
                TrySendError::Full((shard, kind)) | TrySendError::Disconnected((shard, kind)),
            ) = to_sync.try_send(owed)
                && let Some(slot) = shards.slot(&shard)
            {
                let mut held = lock(&slot);
                match kind {
                    Owed::Checkpoint => held.upkeep.sync_queued = false,
                    Owed::Leases => held.upkeep.lease_queued = false,
                }
            }
        }
    }
}

fn send_syncs(shards: &Weak<StockShards>, syncs: &Receiver<(ShardId, Owed)>) {
    while let Ok((shard, kind)) = syncs.recv() {
        let Some(shards) = shards.upgrade() else {
            return;
        };
        // A sync that panics is dropped, not the thread: every later sync
        // still runs.
        let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
            Owed::Checkpoint => shards.sync_global_checkpoint(&shard),
            Owed::Leases => {
                shards.sync_retention_leases(&shard, super::primary_group::now_millis())
            }
        }));
        if sent.is_err() {
            oss_obs::error!(
                "a stock shard sync panicked",
                index = shard.index.name.as_str(),
                shard = shard.id
            );
        }
    }
}

impl StockShards {
    /// One pass over every copy held here at `now`: the syncs primaries
    /// are owed.
    pub(super) fn upkeep(&self, now: Instant) -> Vec<(ShardId, Owed)> {
        let state = self.recoveries.committed.get();
        let mut owed = Vec::new();
        for (shard, slot) in self.held() {
            let knobs = knobs(state.as_deref(), &shard);
            let tended = self.tend((&shard, &slot), knobs, now);
            if tended.leases {
                // ALLOC: one shard id a primary owed, at most once an interval.
                owed.push((shard.clone(), Owed::Leases));
            }
            if tended.sync {
                owed.push((shard, Owed::Checkpoint));
            }
        }
        owed
    }

    /// Every copy held here, with its shard id.
    fn held(&self) -> Vec<(ShardId, Arc<Mutex<Slot>>)> {
        let names: Vec<_> = self
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|((name, id), uuid)| ShardId {
                index: oss_stock_wire::shard::Index {
                    // ALLOC: one shard id a copy a pass.
                    name: name.clone(),
                    uuid: uuid.clone(),
                },
                id: *id,
            })
            .collect();
        names
            .into_iter()
            .filter_map(|shard| self.slot(&shard).map(|slot| (shard, slot)))
            .collect()
    }

    /// Keeps one copy at `now`; a copy whose engine fails meanwhile is let
    /// go as any request it fails.
    pub(super) fn tend(
        &self,
        (shard, slot): (&ShardId, &Arc<Mutex<Slot>>),
        knobs: Knobs,
        now: Instant,
    ) -> Tended {
        let mut held = lock(slot);
        let mut done = Tended::default();
        let Some((max_seq_no, uncommitted)) =
            held.with(|s| (s.seq_no_stats().max_seq_no, s.has_uncommitted_operations()))
        else {
            return done;
        };
        let upkeep = &mut held.upkeep;
        // Java marks a shard active when it opens and on each write: here a
        // copy first seen with operations no flush committed (replayed at
        // open, or recovered) starts its idle clock as a write would.
        let written = match upkeep.seen {
            Some(seen) => seen != max_seq_no,
            None => uncommitted,
        };
        if written {
            upkeep.last_write = Some(now);
        }
        upkeep.seen = Some(max_seq_no);
        let idle = upkeep
            .last_write
            .is_some_and(|at| now.saturating_duration_since(at) >= SHARD_INACTIVE);
        if idle {
            upkeep.last_write = None;
        }
        // Java skips a search-idle copy only when its refresh interval is
        // not set on the index (`scheduledRefresh`).
        let searched = knobs.explicit_refresh
            || upkeep
                .searched
                .is_some_and(|at| now.saturating_duration_since(at) < knobs.search_idle);
        let refresh = searched
            && knobs.refresh_every.is_some_and(|every| {
                held.refreshed
                    .is_none_or(|at| now.saturating_duration_since(at) >= every)
            });
        // A merge published on a copy no longer written: nothing else
        // commits it, so the upkeep does, as Java flushes an inactive
        // shard once its merges end.
        let merged = held.upkeep.last_write.is_none()
            && held
                .merges
                .owed
                .swap(false, std::sync::atomic::Ordering::Relaxed);
        let check_sync = held
            .upkeep
            .sync_checked
            .is_none_or(|at| now.saturating_duration_since(at) >= knobs.sync_every);
        let mut outcome = held.with(|s| -> Result<(), EngineError> {
            if let Some(threshold) = knobs.faiss_build_threshold {
                s.set_stock_faiss_build_threshold(threshold);
            }
            // A merge the node's gate refused is tried again each tick,
            // not at each bulk.
            s.retry_refused_merge();
            if idle || merged || s.should_periodically_flush(knobs.flush_threshold) {
                s.flush(false)?;
                done.flushed = true;
            } else if s.should_roll_translog_generation(knobs.generation_threshold) {
                s.roll_translog_generation()?;
                done.rolled = true;
            }
            if refresh {
                s.refresh()?;
                done.refreshed = true;
            }
            Ok(())
        });
        if done.refreshed {
            held.refreshed = Some(now);
        }
        if matches!(outcome, Some(Ok(()))) && check_sync {
            match held.with_primary(maybe_sync) {
                Some(Ok(owed)) => {
                    done.sync = owed && !held.upkeep.sync_queued;
                    held.upkeep.sync_queued |= owed;
                }
                Some(Err(e)) => outcome = Some(Err(e)),
                None => {}
            }
            held.upkeep.sync_checked = Some(now);
        }
        let leading = held
            .group
            .as_ref()
            .is_some_and(|g| g.is_primary_mode() && !g.is_relocated() && !g.is_handing_off());
        let leases_due = leading
            && !held.upkeep.lease_queued
            && held
                .upkeep
                .lease_checked
                .is_none_or(|at| now.saturating_duration_since(at) >= LEASE_SYNC_INTERVAL);
        if matches!(outcome, Some(Ok(()))) && leases_due {
            done.leases = true;
            held.upkeep.lease_queued = true;
            held.upkeep.lease_checked = Some(now);
        }
        if let Some(Err(e)) = outcome {
            oss_obs::warn!(
                "stock shard upkeep failed",
                index = shard.index.name.as_str(),
                shard = shard.id,
                why = e.to_string().as_str()
            );
            if held.with(|s| s.failure().is_some()).unwrap_or(false) {
                self.lose((shard, slot), held, &e.to_string());
            }
        }
        done
    }
}

/// `maybeSyncGlobalCheckpoint` on a primary in primary mode, not handing
/// off: once every operation is under the global checkpoint, whether a
/// copy lags it, which only a sync's replica phase tells the copy; the
/// primary's translog is synced first, as the sync's primary phase does.
fn maybe_sync(
    engine: &mut oss_stock_engine::engine::LocalShard<'_>,
    group: &mut super::primary_group::Group,
) -> Result<bool, EngineError> {
    if !group.is_primary_mode() || group.is_relocated() || group.is_handing_off() {
        return Ok(false);
    }
    let stats = engine.seq_no_stats();
    let global_checkpoint = group.advance(stats.local_checkpoint);
    engine.set_global_checkpoint(global_checkpoint);
    if stats.max_seq_no != global_checkpoint {
        return Ok(false);
    }
    // The sync's primary phase persists the global checkpoint first; with
    // `request` durability nothing else syncs the translog for it.
    let lags = group.lags();
    if lags && engine.synced_global_checkpoint() < global_checkpoint {
        engine.sync()?;
    }
    Ok(lags)
}
