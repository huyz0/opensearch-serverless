//! Deletes no member saw (`docs/specs/stock-index-delete`, AC-3): a
//! `hybrid` index deleted while every member was down, or while the
//! designated one had not filed yet. A watermark register under the base
//! holds the newest tombstone time a designated member has handled. When a
//! member becomes designated it reads the watermark (one GET), probes each
//! newer tombstone of a deleted index (one HEAD of shard 0's commit
//! register, then on a hit a LIST of the index's keys, one a thousand,
//! for its shard count), files an intent for each hit, and writes the
//! watermark (one conditional PUT). After that each clean drain moves the
//! watermark up to the state's newest tombstone, one PUT when it moved, so
//! the next member to take over probes only what came since. The
//! watermark never passes a delete not yet filed: it moves only to the
//! newest tombstone this member filed every delete up to. A failed
//! filing, a tombstone of an index the previous applied state did not hold,
//! and another member's write each hold it until a walk. Tombstone times come
//! from whichever node managed the cluster, so a walk looks back
//! [`SKEW_MILLIS`] before the watermark for a manager whose clock was
//! behind; those tombstones cost a HEAD each again. Java keeps the
//! last 500 tombstones, which bounds a walk; deletes older than that, and
//! the settings records of deletes nobody saw, are left to an operator.

use oss_blob::register::{ABSENT_GENERATION, SwapOutcome};
use oss_blob::{BlobError, MAX_LIST_KEYS};
use oss_format::ShardRef;
use oss_stock_cluster_state::ClusterState;

use super::super::deleted::{deleted, tombstones};
use super::super::reclaim_intent::{Intent, MAX_SHARDS};
use super::{Drained, Next, Reclaim, delay_millis, lock};

/// The watermark's key under the base, beside the intents' prefix.
pub(crate) const WATERMARK: &str = "stock-reclaim-watermark";

/// How far before the watermark a walk looks: clocks of successive
/// managers may disagree by this much.
const SKEW_MILLIS: i64 = 10 * 60 * 1000;

/// The watermark as last read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    /// The newest tombstone time handled, epoch milliseconds; -1 for none.
    pub(super) millis: i64,
    /// The register's generation, for the next conditional write.
    pub(super) generation: u64,
}

impl Reclaim {
    /// One drain pass on the drain thread: the walk first when this member
    /// has not walked since it became designated, then the drain, then the
    /// watermark moved up after a clean drain. Answers what the drain found
    /// and whether the walk is done.
    pub(super) fn pass(
        &self,
        state: &ClusterState,
        (walk, epoch): (bool, u64),
        now: i64,
    ) -> (Drained, bool) {
        let mut moved = true;
        if walk {
            match self.walk(state, epoch) {
                Ok(m) => moved = m,
                Err(why) => {
                    oss_obs::warn!("stock reclaim walk failed", why = &why);
                    return (Drained::Failed(None), false);
                }
            }
        }
        if walk {
            // The drain below lists what the walk filed: an intent filed
            // after this is noted again and kept.
            lock(&self.schedule).filed = None;
        }
        let drained = self.drain(now);
        if moved && matches!(drained, Drained::Next(_)) {
            match self.advance(epoch) {
                Ok(m) => moved = m,
                Err(why) => oss_obs::warn!("stock reclaim watermark not moved", why = &why),
            }
        }
        // A conflict with another member's write walks again.
        (drained, moved)
    }

    /// Notes that `saw` handled `state` while designated: with every delete
    /// it shows filed (`whole`), the watermark may move up to its newest
    /// tombstone; otherwise it holds, and the next pass walks again.
    pub(super) fn noted(&self, state: &ClusterState, whole: bool) {
        let mut schedule = lock(&self.schedule);
        if whole {
            let newest = newest_tombstone(state);
            schedule.covered = schedule.covered.map(|c| c.max(newest));
            return;
        }
        schedule.next = Next::Unknown;
        schedule.epoch = schedule.epoch.wrapping_add(1);
        (schedule.walked, schedule.covered) = (false, None);
    }

    /// Whether `state` holds a tombstone of an index the last state seen
    /// did not hold: created and deleted between two states this member
    /// applied, so `saw` could not tell whether it was `hybrid`. Notes the
    /// state's uuids for the next.
    pub(super) fn unexplained(&self, state: &ClusterState) -> bool {
        // ALLOC: one uuid an index or tombstone of the state, once a state.
        let now: std::collections::HashSet<String> = state
            .metadata
            .indices
            .iter()
            .filter_map(|(_, i)| i.settings.get("index.uuid").map(str::to_owned))
            .chain(tombstones(state).iter().map(|t| t.index.uuid.clone()))
            .collect();
        let before = std::mem::replace(&mut *lock(&self.known), now);
        tombstones(state)
            .iter()
            .any(|t| !before.contains(&t.index.uuid))
    }

    /// Files an intent for each `hybrid` index `state` tombstoned after the
    /// watermark whose storage is still in the bucket, then writes the
    /// watermark.
    fn walk(&self, state: &ClusterState, epoch: u64) -> Result<bool, String> {
        let mark = self.read_mark()?;
        let since = mark.map_or(-1, |m| m.millis);
        lock(&self.schedule).mark = mark;
        let delay = delay_millis(state, self.ttl_millis);
        let mut probed = 0usize;
        for t in tombstones(state) {
            let old = t.delete_date_millis <= since.saturating_sub(SKEW_MILLIS);
            if old || !deleted(state, &t.index.uuid) {
                continue;
            }
            probed = probed.saturating_add(1);
            if let Some(shards) = self.probe(&t.index.name, &t.index.uuid)? {
                let filed = self.file(&Intent {
                    due: t.delete_date_millis.saturating_add(delay),
                    // ALLOC: one intent a missed delete found, at most 500.
                    uuid: t.index.uuid.clone(),
                    name: t.index.name.clone(),
                    shards,
                    records: Vec::new(),
                });
                if !filed {
                    return Err("an intent not filed".to_owned());
                }
            }
        }
        oss_obs::info!("stock reclaim walked", tombstones = probed, since = since);
        let newest = newest_tombstone(state);
        let mut schedule = lock(&self.schedule);
        if schedule.epoch != epoch {
            // A filing failed or designation moved meanwhile: walk again.
            return Ok(false);
        }
        schedule.covered = Some(schedule.covered.map_or(newest, |c| c.max(newest)));
        drop(schedule);
        self.advance(epoch)
    }

    /// Moves the watermark up to the newest tombstone every delete up to
    /// which is filed: no request when it is there already, or when the
    /// watermark could not be read. `false` when another member's write
    /// or a failed filing since `epoch` means walking again.
    fn advance(&self, epoch: u64) -> Result<bool, String> {
        let (mark, covered) = {
            let schedule = lock(&self.schedule);
            if schedule.epoch != epoch {
                return Ok(false);
            }
            (schedule.mark, schedule.covered)
        };
        let (Some(mark), Some(newest)) = (mark, covered) else {
            return Ok(true);
        };
        if newest <= mark.millis {
            return Ok(true);
        }
        // ALLOC: the watermark's key and value, once a move.
        let key = format!("{}{WATERMARK}", self.stores.base);
        let value = newest.to_string();
        let written = self
            .stores
            .store
            .swap_register(&key, mark.generation, value.as_bytes())
            .map_err(|e| e.to_string())?;
        let next = match written {
            SwapOutcome::Applied(generation) => Some(Mark {
                millis: newest,
                generation,
            }),
            // Another member moved it: walk again from what it holds.
            _ => None,
        };
        let mut schedule = lock(&self.schedule);
        if schedule.mark == Some(mark) {
            schedule.mark = next;
        }
        Ok(next.is_some())
    }

    /// The watermark: -1 when there is none, `None` when it cannot be
    /// read (the walk then probes every tombstone and moves nothing).
    fn read_mark(&self) -> Result<Option<Mark>, String> {
        // ALLOC: the watermark's key, once a walk.
        let key = format!("{}{WATERMARK}", self.stores.base);
        let mut buf = [0u8; 64];
        let read = match self.stores.store.read_register(&key, &mut buf) {
            Ok(read) => read,
            Err(e @ (BlobError::InvalidArgument(_) | BlobError::Protocol(_))) => {
                oss_obs::warn!("stock reclaim watermark unreadable", why = &e.to_string());
                return Ok(None);
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(Some(match read {
            Some(r) => Mark {
                millis: std::str::from_utf8(buf.get(..r.len).unwrap_or_default())
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(-1),
                generation: r.generation,
            },
            None => Mark {
                millis: -1,
                generation: ABSENT_GENERATION,
            },
        }))
    }

    /// The shard count of the deleted index `name`/`uuid` when its storage
    /// is still in the bucket; `None` when shard 0 has no commit register.
    fn probe(&self, name: &str, uuid: &str) -> Result<Option<u32>, String> {
        let s = &self.stores;
        let shard = |shard| ShardRef {
            index: name,
            uuid,
            shard,
        };
        let Ok(register) = shard(0).manifest_key(&s.base) else {
            return Ok(None);
        };
        let held = |key: &str| -> Result<bool, String> {
            match &s.shard_registers {
                Some(state) => state
                    .generation(key)
                    .map(|g| g != ABSENT_GENERATION)
                    .map_err(|e| e.to_string()),
                None => s
                    .store
                    .head(key)
                    .map(|m| m.is_some())
                    .map_err(|e| e.to_string()),
            }
        };
        if !held(&register)? {
            return Ok(None);
        }
        let mut shards = 0u32;
        if let Ok(base) = shard(0).base_path(&s.base) {
            // The index's container: `segments/<name>#<uuid>#`.
            let prefix = base
                .trim_end_matches('/')
                .trim_end_matches(|c: char| c.is_ascii_digit());
            // ALLOC: two keys, reused across pages.
            let (mut after, mut last) = (String::new(), String::new());
            loop {
                // A probe hit lists the index's keys for its shard count; the
                // purge lists the same keys again to delete them.
                let start = (!after.is_empty()).then_some(after.as_str());
                let store = &s.store;
                // LIST: one a thousand keys of the deleted index, once a missed delete.
                let page = store
                    .list_prefix(prefix, start, MAX_LIST_KEYS, &mut |key, _| {
                        let n = key
                            .get(prefix.len()..)
                            .and_then(|rest| rest.split('/').next())
                            .and_then(|n| n.parse::<u32>().ok());
                        if let Some(n) = n.filter(|n| *n < MAX_SHARDS) {
                            shards = shards.max(n.saturating_add(1));
                        }
                        last.clear();
                        last.push_str(key);
                    })
                    .map_err(|e| e.to_string())?;
                if !page.truncated || last.is_empty() || last == after {
                    break;
                }
                std::mem::swap(&mut after, &mut last);
            }
        }
        if s.shard_registers.is_some() {
            // Registers held elsewhere may outnumber the containers listed.
            while shards < MAX_SHARDS {
                let Ok(key) = shard(shards).manifest_key(&s.base) else {
                    break;
                };
                if !held(&key)? {
                    break;
                }
                shards = shards.saturating_add(1);
            }
        }
        Ok(Some(shards.clamp(1, MAX_SHARDS)))
    }
}

/// `state`'s newest tombstone time; -1 for none.
pub(super) fn newest_tombstone(state: &ClusterState) -> i64 {
    tombstones(state)
        .iter()
        .map(|t| t.delete_date_millis)
        .max()
        .unwrap_or(-1)
}

#[cfg(test)]
#[path = "reclaim_missed_tests.rs"]
mod tests;
