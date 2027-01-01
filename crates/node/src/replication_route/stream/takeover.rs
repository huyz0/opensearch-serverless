//! A follow left in its first copy by a node that is gone, taken over by
//! its registry bucket's server (`docs/specs/replication` AC-21).
//!
//! A read of a bucket that finds a `bootstrapping` follow notes it here
//! with when to look again: at once when the live members change, if its
//! starter was live; two lease lifetimes after its start, if it is young.
//! Looking again reads its record, one GET; a follow whose starter is gone
//! and whose start (or last takeover) is older than that is claimed by a
//! swap of its record naming this process and the time, so its starter's
//! copy, if it ever comes back, lands nothing more, and its first copy runs
//! again here, at most `max_copies` at once. A record naming this process
//! whose copy no longer runs here is run again. A member change reads only
//! the follows whose starter left; nothing is read while none waits.

use std::sync::Arc;

use oss_format::NodeLease;

use super::super::ReplicationService;
use super::super::bootstrap::Job;
use super::super::settings::Tuning;
use super::{BUCKET_RETRY_MILLIS, Inner, MAX_NUDGED};
use crate::writer::migrate::follow::{self, Follow, State, Why};

/// The lease lifetime assumed of members that name none.
const LIFETIME_MILLIS: u64 = 60_000;
/// How long a first copy whose record names no starter (an older build
/// wrote it) is left to that starter: its copy is fenced only by the
/// record's generation, so it is given far longer than a lease.
const NO_STARTER_MILLIS: u64 = 3_600_000;

/// A first copy on another process, as a bucket read found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Waiting {
    /// The registry bucket it was read from.
    pub(super) bucket: u32,
    /// When it is looked at again; `u64::MAX`: once its starter leaves the
    /// live members.
    pub(super) at: u64,
    /// The process its record names, `(node, ephemeral)`.
    pub(super) starter: Option<(String, String)>,
}

/// The longest lease lifetime any of `live` says.
fn lifetime(live: &[NodeLease]) -> u64 {
    live.iter()
        .filter_map(|l| l.lifetime_millis)
        .filter_map(|l| u64::try_from(l).ok())
        .max()
        .unwrap_or(LIFETIME_MILLIS)
}

/// When `record`'s first copy may be taken from a starter no live lease
/// names: two lease lifetimes after its start or its last takeover,
/// whichever is later, so a view of the members that does not know its
/// copier yet does not take it.
pub(super) fn takeable_at(live: &[NodeLease], record: &Follow) -> u64 {
    let from = record
        .started_millis
        .max(record.claimed_millis.unwrap_or(0));
    let wait = if record.node.is_none() || record.ephemeral.is_none() {
        NO_STARTER_MILLIS.max(lifetime(live).saturating_mul(2))
    } else {
        lifetime(live).saturating_mul(2)
    };
    from.saturating_add(wait)
}

/// The process `record` names, `(node, ephemeral)`.
fn starter_of(record: &Follow) -> Option<(String, String)> {
    record.node.clone().zip(record.ephemeral.clone())
}

/// Whether `live` names process `starter`.
fn is_live(live: &[NodeLease], starter: &(String, String)) -> bool {
    live.iter()
        .any(|l| l.node_id == starter.0 && l.ephemeral_id == starter.1)
}

/// When to look at `record`'s first copy, on another process, again by
/// the live members `live` at `now`: `None` to take it now, `u64::MAX`
/// once its starter leaves the members.
pub(super) fn look_again(live: &[NodeLease], record: &Follow, now: u64) -> Option<u64> {
    if live.is_empty() {
        // The members are not known yet.
        return Some(u64::MAX);
    }
    if starter_of(record).is_some_and(|s| is_live(live, &s)) {
        return Some(u64::MAX);
    }
    let at = takeable_at(live, record);
    (at > now).then_some(at)
}

/// Notes first copy `follower` as `waiting`. Past [`MAX_NUDGED`] follows
/// waiting so, it waits for the next read of its bucket.
pub(super) fn note(inner: &mut Inner, follower: &str, waiting: Waiting) {
    if inner.first_copies.len() < MAX_NUDGED || inner.first_copies.contains_key(follower) {
        // ALLOC: one name a waiting first copy, at most MAX_NUDGED.
        inner.first_copies.insert(follower.to_owned(), waiting);
    }
}

/// Has each first copy in `inner` whose starter `live` no longer names,
/// and that waited for that, looked at again at `now`.
pub(super) fn starters_left(inner: &mut Inner, live: &[NodeLease], now: u64) {
    if live.is_empty() {
        return;
    }
    for waiting in inner.first_copies.values_mut() {
        let gone = waiting.starter.as_ref().is_none_or(|s| !is_live(live, s));
        if waiting.at == u64::MAX && gone {
            waiting.at = now;
        }
    }
}

impl ReplicationService {
    /// Notes `record`, a follow in its first copy read from bucket `b`, to
    /// look at again; one whose time is now is looked at in this round.
    pub(super) fn watch_first_copy(&self, record: &Follow, b: u32) {
        let now = crate::clock::now_millis();
        let at = if self.names_this_process(record) {
            if self.first_copy_runs(&record.follower) {
                self.stream.lock().first_copies.remove(&record.follower);
                return;
            }
            // Its copy here ended without writing its end: run it again,
            // after a pause, so a copy that always ends so is not rerun
            // in a loop.
            oss_obs::warn!(
                "replication first copy of this process is not running",
                index = record.follower.as_str()
            );
            now.saturating_add(BUCKET_RETRY_MILLIS)
        } else {
            let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
            look_again(&live, record, now).unwrap_or(now)
        };
        let waiting = Waiting {
            bucket: b,
            at,
            starter: starter_of(record),
        };
        note(&mut self.stream.lock(), &record.follower, waiting);
    }

    /// Whether `record` names this process as its first copy's.
    fn names_this_process(&self, record: &Follow) -> bool {
        record.node.as_deref() == Some(self.node.as_str())
            && record.ephemeral.as_deref() == Some(self.ephemeral.as_str())
    }

    /// Has every first copy whose starter left the live members looked at
    /// again now: a change that keeps each starter costs nothing.
    pub(super) fn members_moved(&self) {
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        starters_left(&mut self.stream.lock(), &live, crate::clock::now_millis());
    }

    /// Looks again at each first copy whose time came, taking over those
    /// whose starter is gone, at most `tuning.copies` running here at once.
    pub(super) fn first_copies(self: &Arc<Self>, tuning: &Tuning, now: u64) {
        let due: Vec<(String, u32)> = {
            let inner = self.stream.lock();
            inner
                .first_copies
                .iter()
                .filter(|(_, w)| w.at <= now)
                .map(|(name, w)| (name.clone(), w.bucket))
                .collect()
        };
        for (follower, b) in due {
            let mut inner = self.stream.lock();
            let Some(waiting) = inner.first_copies.remove(&follower) else {
                continue;
            };
            if !inner.served.contains_key(&b) {
                continue;
            }
            drop(inner);
            // The copy's memory before its record is read: without it the
            // follow waits, costing no request.
            let reserved = match super::super::bootstrap::reserve_copy(&self.budget) {
                Ok(reserved) => Some(reserved),
                Err(_) if self.first_copies_running() < tuning.copies => {
                    oss_obs::warn!(
                        "replication first copy waits for memory",
                        index = follower.as_str()
                    );
                    None
                }
                Err(_) => None,
            };
            if self.first_copies_running() >= tuning.copies || reserved.is_none() {
                let at = now.saturating_add(BUCKET_RETRY_MILLIS);
                note(
                    &mut self.stream.lock(),
                    &follower,
                    Waiting { at, ..waiting },
                );
                continue;
            }
            match follow::read(&*self.store, &self.base, &follower) {
                Ok(Some((record, generation))) if record.state == State::Bootstrapping => {
                    let take = if self.names_this_process(&record) {
                        !self.first_copy_runs(&follower)
                    } else {
                        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
                        match look_again(&live, &record, crate::clock::now_millis()) {
                            Some(at) => {
                                let waiting = Waiting {
                                    bucket: b,
                                    at,
                                    starter: starter_of(&record),
                                };
                                note(&mut self.stream.lock(), &follower, waiting);
                                false
                            }
                            None => true,
                        }
                    };
                    if let (true, Some(reserved)) = (take, reserved) {
                        self.take_first_copy(record, generation, b, reserved);
                    }
                }
                // Moved on, ended or gone: a bucket read deals with it.
                Ok(_) => {}
                Err(e) => {
                    oss_obs::warn!(
                        "replication record not read for a takeover",
                        index = follower.as_str(),
                        reason = e.as_str()
                    );
                    let at = crate::clock::now_millis().saturating_add(BUCKET_RETRY_MILLIS);
                    note(
                        &mut self.stream.lock(),
                        &follower,
                        Waiting { at, ..waiting },
                    );
                }
            }
        }
    }

    /// Claims `record`'s first copy, read at `generation` in bucket `b`,
    /// for this process, and runs it again here.
    fn take_first_copy(
        self: &Arc<Self>,
        record: Follow,
        generation: u64,
        b: u32,
        reserved: oss_mem::Reservation,
    ) {
        let mut claimed = record;
        claimed.node = Some(self.node.clone());
        claimed.ephemeral = Some(self.ephemeral.clone());
        claimed.claimed_millis = Some(crate::clock::now_millis());
        let generation = match follow::swap(&*self.store, &self.base, generation, &claimed) {
            Ok(Some(written)) => written,
            // Moved meanwhile: the next read of its bucket looks again.
            Ok(None) => return,
            Err(e) => {
                oss_obs::warn!(
                    "replication first copy not taken over",
                    index = claimed.follower.as_str(),
                    reason = e.as_str()
                );
                // Its swap may have landed: looked at again, as this
                // process's copy that does not run (no starter: its time
                // is already set, so a member change does not move it).
                let waiting = Waiting {
                    bucket: b,
                    at: crate::clock::now_millis().saturating_add(BUCKET_RETRY_MILLIS),
                    starter: None,
                };
                note(&mut self.stream.lock(), &claimed.follower, waiting);
                return;
            }
        };
        oss_obs::info!(
            "replication first copy taken over",
            index = claimed.follower.as_str(),
            started_millis = claimed.started_millis
        );
        let Some((_, leader, leader_base)) = self.leader(&claimed.leader_alias) else {
            // The remote is not configured here: failed, naming why.
            // ALLOC: error path; one message.
            let why = format!("remote [{}] is not configured", claimed.leader_alias);
            let reason = Some((Why::FirstCopyFailed, why));
            if let Ok(Some(_)) = self.rewrite(&claimed, generation, State::Failed, reason) {
                self.remove_entry(&claimed);
            }
            return;
        };
        let job = Job {
            record: claimed,
            generation,
            leader,
            leader_base,
            reserved: std::sync::Mutex::new(Some(reserved)),
        };
        // A thread that cannot start moves the record to `failed`.
        let _ = self.spawn_bootstrap(job);
    }
}

#[cfg(test)]
#[path = "takeover_tests.rs"]
mod tests;
