//! A follow left in its first copy by a node that is gone, taken over by
//! its registry bucket's server (`docs/specs/replication` AC-21).
//!
//! A read of a bucket that finds a `bootstrapping` follow notes it here
//! with when to look again: at once when the live members change, if its
//! starter was live; two lease lifetimes after its start, if it is young.
//! Looking again reads its record, one GET; a follow whose starter is gone
//! and whose start is older than that is claimed by a swap of its record
//! naming this process, so its starter's copy, if it ever comes back,
//! lands nothing more, and its first copy runs again here. Nothing is
//! read while no follow waits so.

use std::sync::Arc;

use oss_format::NodeLease;

use super::super::ReplicationService;
use super::super::bootstrap::Job;
use super::{Inner, MAX_NUDGED};
use crate::writer::migrate::bucket::{self, Entry, Kind};
use crate::writer::migrate::follow::{self, Follow, State};

/// The lease lifetime assumed of members that name none.
const LIFETIME_MILLIS: i64 = 60_000;

/// When a first copy started at `started` may be taken from a starter
/// no live lease names: two lease lifetimes after, the longest any member
/// says, so a view of the members that does not know the starter yet does
/// not take it.
pub(super) fn takeable_at(live: &[NodeLease], started: u64) -> u64 {
    let lifetime = live
        .iter()
        .filter_map(|l| l.lifetime_millis)
        .max()
        .unwrap_or(LIFETIME_MILLIS);
    let twice = u64::try_from(lifetime).unwrap_or(60_000).saturating_mul(2);
    started.saturating_add(twice)
}

/// When to look at `record`'s first copy again by the live members `live`
/// at `now`: `None` to take it now, `u64::MAX` once the members change.
pub(super) fn look_again(live: &[NodeLease], record: &Follow, now: u64) -> Option<u64> {
    if live.is_empty() {
        // The members are not known yet.
        return Some(u64::MAX);
    }
    let starter_live = match (&record.node, &record.ephemeral) {
        (Some(node), Some(ephemeral)) => live
            .iter()
            .any(|l| &l.node_id == node && &l.ephemeral_id == ephemeral),
        // An older build's record names no starter: only its age counts.
        _ => false,
    };
    if starter_live {
        return Some(u64::MAX);
    }
    let at = takeable_at(live, record.started_millis);
    (at > now).then_some(at)
}

/// Notes first copy `follower`, in bucket `b`, to look at again at `at`.
/// Past [`MAX_NUDGED`] follows waiting so, it waits for the next read of
/// its bucket.
pub(super) fn note(inner: &mut Inner, follower: &str, b: u32, at: u64) {
    if inner.first_copies.len() < MAX_NUDGED || inner.first_copies.contains_key(follower) {
        // ALLOC: one name a waiting first copy, at most MAX_NUDGED.
        inner.first_copies.insert(follower.to_owned(), (b, at));
    }
}

impl ReplicationService {
    /// Notes `record`, a follow in its first copy read from bucket `b`, to
    /// look at again; one whose time is now is looked at in this round.
    pub(super) fn watch_first_copy(&self, record: &Follow, b: u32) {
        if self.runs_here(record) {
            self.stream.lock().first_copies.remove(&record.follower);
            return;
        }
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        let now = crate::clock::now_millis();
        let at = look_again(&live, record, now).unwrap_or(now);
        note(&mut self.stream.lock(), &record.follower, b, at);
    }

    /// Whether `record`'s first copy runs in this process.
    fn runs_here(&self, record: &Follow) -> bool {
        record.node.as_deref() == Some(self.node.as_str())
            && record.ephemeral.as_deref() == Some(self.ephemeral.as_str())
    }

    /// Has every first copy that waited for the members to change looked at
    /// again now.
    pub(super) fn members_moved(&self) {
        let now = crate::clock::now_millis();
        for (_, at) in self.stream.lock().first_copies.values_mut() {
            if *at == u64::MAX {
                *at = now;
            }
        }
    }

    /// Looks again at each first copy whose time came, taking over those
    /// whose starter is gone.
    pub(super) fn first_copies(self: &Arc<Self>, now: u64) {
        let due: Vec<(String, u32)> = {
            let inner = self.stream.lock();
            inner
                .first_copies
                .iter()
                .filter(|(_, (_, at))| *at <= now)
                .map(|(name, (b, _))| (name.clone(), *b))
                .collect()
        };
        for (follower, b) in due {
            self.stream.lock().first_copies.remove(&follower);
            if !self.stream.lock().served.contains_key(&b) {
                continue;
            }
            match follow::read(&*self.store, &self.base, &follower) {
                Ok(Some((record, generation))) if record.state == State::Bootstrapping => {
                    if self.runs_here(&record) {
                        continue;
                    }
                    let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
                    match look_again(&live, &record, crate::clock::now_millis()) {
                        Some(at) => note(&mut self.stream.lock(), &follower, b, at),
                        None => self.take_first_copy(record, generation, b),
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
                    let at = crate::clock::now_millis().saturating_add(super::BUCKET_RETRY_MILLIS);
                    note(&mut self.stream.lock(), &follower, b, at);
                }
            }
        }
    }

    /// Claims `record`'s first copy, read at `generation` in bucket `b`,
    /// for this process, and runs it again here.
    fn take_first_copy(self: &Arc<Self>, record: Follow, generation: u64, b: u32) {
        let mut claimed = record;
        claimed.node = Some(self.node.clone());
        claimed.ephemeral = Some(self.ephemeral.clone());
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
                let at = crate::clock::now_millis().saturating_add(super::BUCKET_RETRY_MILLIS);
                note(&mut self.stream.lock(), &claimed.follower, b, at);
                return;
            }
        };
        oss_obs::info!(
            "replication first copy taken over",
            index = claimed.follower.as_str(),
            started_millis = claimed.started_millis
        );
        self.name_runner(&claimed);
        let Some((_, leader, leader_base)) = self.leader(&claimed.leader_alias) else {
            // The remote is not configured here: failed, naming why.
            // ALLOC: error path; one message.
            let why = format!("remote [{}] is not configured", claimed.leader_alias);
            if let Ok(Some(_)) = self.rewrite(&claimed, generation, State::Failed, Some(why)) {
                self.mark_final(&claimed);
            }
            return;
        };
        let job = Job {
            record: claimed,
            generation,
            leader,
            leader_base,
        };
        // A thread that cannot start moves the record to `failed`.
        let _ = self.spawn_bootstrap(job);
    }

    /// Names this process as `record`'s runner in its registry entry: best
    /// effort, as the record is the truth.
    fn name_runner(&self, record: &Follow) {
        let entry = Entry {
            // ALLOC: one entry a takeover.
            id: record.follower.clone(),
            kind: Kind::Replication,
            // ALLOC: as above.
            source: format!("{}:{}", record.leader_alias, record.leader_index),
            target: record.follower.clone(),
            state: bucket::State::Active,
            started_millis: record.started_millis,
            runner: Some((self.node.clone(), self.ephemeral.clone())),
        };
        let put = self.bucket_count().and_then(|count| {
            bucket::put(
                &*self.store,
                &bucket::replications(&self.base),
                count,
                &entry,
            )
        });
        if let Err(e) = put {
            oss_obs::warn!(
                "replication entry not moved to its new runner",
                index = record.follower.as_str(),
                reason = e.as_str()
            );
        }
    }
}

#[cfg(test)]
#[path = "takeover_tests.rs"]
mod tests;
