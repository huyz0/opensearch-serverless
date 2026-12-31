//! What the worker does with a step's outcome (docs/specs/replication
//! AC-18 to AC-20): schedules the shard again, hands it to a copy, or
//! drops the follow; and writes the follow's record only when the reason
//! it should hold changes, or when it fails.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use oss_meta::Seen;

use super::super::ReplicationService;
use super::held::{Came, Table};
use super::step::{Job, Outcome, kind};
use super::{Inner, Tuning};
use crate::writer::migrate::bucket;
use crate::writer::migrate::follow::{self, Follow, Reason, State, Why};

/// The reason a held follow's record is taken to hold after a write of it
/// failed: no reason is this, so the next settle writes again.
const UNWRITTEN: &str = "the record's reason is not known";

/// What the reason of a follow a step paused begins with, as stock's.
pub(in super::super) const AUTO_PAUSED: &str = "AutoPaused: ";

/// What a settled step asks of the caller, done outside the lock.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Then {
    /// Nothing.
    Nothing,
    /// The follow is no longer held: a step that landed after its drop
    /// told the janitor of a shard it no longer serves.
    NotHeld,
    /// Write the record, from this generation, with this reason.
    Reason(u64, Reason),
    /// The follow was dropped: tell its janitor.
    Ended,
    /// The follow was dropped: write it paused (failed, for a follower
    /// that is gone) with why, from this generation, and tell its janitor.
    Failed(u64, Why, String),
}

impl ReplicationService {
    /// Puts `outcome`, of a step of `follow`'s shard `shard` that saw
    /// `seen`, into what the worker holds, writing the record when it asks
    /// for that, and starts the copies waiting.
    pub(super) fn settle(
        self: &Arc<Self>,
        follow: &Arc<Follow>,
        shard: u32,
        outcome: Outcome,
        seen: Seen,
        tuning: &Tuning,
    ) {
        let now = crate::clock::now_millis();
        let landed = outcome == Outcome::Came(Came::Landed);
        let then = {
            let mut inner = self.stream.lock();
            settle_held(&mut inner, (follow, shard), outcome, seen, (now, tuning))
        };
        match then {
            Then::Nothing => {}
            Then::NotHeld => {
                if landed {
                    self.role.follow_ended(&follow.follower_uuid);
                }
            }
            Then::Reason(generation, reason) => {
                self.write_follow(follow, generation, State::Syncing, reason);
            }
            Then::Ended => self.role.follow_ended(&follow.follower_uuid),
            Then::Failed(generation, why, text) => {
                let (state, text) = if why == Why::FollowerGone {
                    (State::Failed, text)
                } else {
                    // A follow that cannot go on pauses, as stock's does,
                    // to be resumed once what stopped it passes.
                    // ALLOC: one reason a follow paused.
                    (State::Paused, format!("{AUTO_PAUSED}{text}"))
                };
                self.write_follow(follow, generation, state, Some((why, text)));
                self.role.follow_ended(&follow.follower_uuid);
            }
        }
        self.pump(tuning);
        self.stream.poke();
    }

    /// Writes `follow`'s record as `state` with `reason`, from
    /// `generation`, and keeps the generation written; a follow the write
    /// finds no longer this one is dropped and its janitor told. A failed
    /// follow's registry entry is marked final, and a paused one's paused,
    /// so no read serves it again.
    fn write_follow(&self, follow: &Arc<Follow>, generation: u64, state: State, reason: Reason) {
        let written = self.rewrite(follow, generation, state, reason);
        match written {
            Ok(Some(at)) => {
                let mut inner = self.stream.lock();
                if let Some(held) = inner.table.get_mut(&follow.follower)
                    && same_follow(&held.follow, follow)
                {
                    held.generation = at;
                }
                drop(inner);
                match state {
                    State::Failed => self.mark_final(follow),
                    State::Paused => self.mark_paused(follow, true),
                    _ => {}
                }
            }
            Ok(None) => {
                let dropped = drop_same(&mut self.stream.lock(), follow);
                if dropped {
                    self.role.follow_ended(&follow.follower_uuid);
                }
            }
            Err(e) => {
                oss_obs::warn!(
                    "replication record not written",
                    index = follow.follower.as_str(),
                    reason = e.as_str()
                );
                // What the record holds is not known now: the next step
                // that settles writes its reason again.
                let mut inner = self.stream.lock();
                if let Some(held) = inner.table.get_mut(&follow.follower)
                    && same_follow(&held.follow, follow)
                {
                    // ALLOC: one reason a record write that failed.
                    held.written = Some(UNWRITTEN.to_owned());
                }
            }
        }
    }

    /// Marks `follow`'s registry entry paused, or active again: one write,
    /// once. A mark not written is put right when its bucket's server
    /// next reads the record. A paused mark reads the record again after
    /// it (one GET) and marks the entry active once more when a resume
    /// moved the record meanwhile: of a pause's mark and a resume's, the
    /// later never leaves a syncing follow's entry paused.
    pub(in super::super) fn mark_paused(&self, follow: &Follow, paused: bool) {
        let root = bucket::replications(&self.base);
        let key = (follow.follower.as_str(), follow.started_millis);
        let marked = self.bucket_count().and_then(|count| {
            bucket::mark_paused(&*self.store, &root, count, key, paused)?;
            if !paused {
                return Ok(());
            }
            let still = follow::read(&*self.store, &self.base, &follow.follower)?;
            let paused_now = still.is_some_and(|(r, _)| {
                r.state == State::Paused && r.epoch == follow.epoch && same_follow(&r, follow)
            });
            if paused_now {
                return Ok(());
            }
            bucket::mark_paused(&*self.store, &root, count, key, false)
        });
        if let Err(e) = marked {
            oss_obs::warn!(
                "replication entry not marked",
                index = follow.follower.as_str(),
                paused = paused,
                reason = e.as_str()
            );
        }
    }

    /// Marks `follow`'s registry entry final: one write, once.
    pub(in super::super) fn mark_final(&self, follow: &Follow) {
        let marked = self.bucket_count().and_then(|count| {
            bucket::mark_final(
                &*self.store,
                &bucket::replications(&self.base),
                count,
                &follow.follower,
                follow.started_millis,
            )
        });
        if let Err(e) = marked {
            oss_obs::warn!(
                "replication entry not marked final",
                index = follow.follower.as_str(),
                reason = e.as_str()
            );
        }
    }

    /// Starts copies of the shards waiting, while fewer than `max_copies`
    /// run and this node's lease stands.
    pub(super) fn pump(self: &Arc<Self>, tuning: &Tuning) {
        if !self.role.lease_standing() {
            return;
        }
        loop {
            let now = crate::clock::now_millis();
            let Some((job, may_create)) = next_copy(&mut self.stream.lock(), tuning, now) else {
                return;
            };
            let me = Arc::clone(self);
            let (follow, shard) = (Arc::clone(&job.follow), job.shard);
            let spawned = std::thread::Builder::new()
                .name("oss-replication-copy".to_owned())
                .spawn(move || {
                    // A copy that panics frees its place and backs off.
                    let (outcome, seen) =
                        catch_unwind(AssertUnwindSafe(|| me.copy_step(&job, may_create)))
                            .unwrap_or_else(|_| {
                                oss_obs::error!(
                                    "replication copy panicked",
                                    index = job.follow.follower.as_str(),
                                    shard = job.shard
                                );
                                (Outcome::Passing(kind::STORE), Seen::default())
                            });
                    me.copy_done();
                    me.settle(&job.follow, job.shard, outcome, seen, &me.tuning());
                });
            if spawned.is_err() {
                self.copy_done();
                let now = crate::clock::now_millis();
                let waits = (tuning.poll, tuning.idle_max);
                let mut inner = self.stream.lock();
                inner
                    .table
                    .after((&follow.follower, shard), Came::Idle, now, waits);
                return;
            }
        }
    }

    fn copy_done(&self) {
        let mut inner = self.stream.lock();
        inner.copies = inner.copies.saturating_sub(1);
    }
}

/// The next shard waiting for a copy, taking a copy's place, while fewer
/// than `max_copies` run; a waiting shard whose follow is no longer held
/// is skipped.
pub(super) fn next_copy(inner: &mut Inner, tuning: &Tuning, now: u64) -> Option<(Job, bool)> {
    while inner.copies < tuning.copies {
        let (follow, shard, may_create) = inner.waiting.pop_front()?;
        let Some(held) = inner.table.get_mut(&follow.follower) else {
            continue;
        };
        let copying = held
            .shards
            .get(usize::try_from(shard).unwrap_or(usize::MAX))
            .is_some_and(|s| s.copying);
        if !same_follow(&held.follow, &follow) || !copying {
            continue;
        }
        let Some((_, copy)) = held.copy.clone() else {
            // No copy to run it with: it is polled again, not lost.
            let waits = (tuning.poll, tuning.idle_max);
            inner
                .table
                .after((&follow.follower, shard), Came::Idle, now, waits);
            continue;
        };
        inner.copies = inner.copies.saturating_add(1);
        let job = Job {
            follow,
            copy,
            shard,
            seen: Seen::default(),
        };
        return Some((job, may_create));
    }
    None
}

/// Settles a step under the lock: what the caller does next.
pub(super) fn settle_held(
    inner: &mut Inner,
    (follow, shard): (&Arc<Follow>, u32),
    outcome: Outcome,
    seen: Seen,
    (now, tuning): (u64, &Tuning),
) -> Then {
    let Some(held) = inner.table.get_mut(&follow.follower) else {
        return Then::NotHeld;
    };
    if !same_follow(&held.follow, follow) {
        return Then::NotHeld;
    }
    let generation = held.generation;
    let Some(s) = held
        .shards
        .get_mut(usize::try_from(shard).unwrap_or(usize::MAX))
    else {
        return Then::Nothing;
    };
    s.seen = seen;
    let came = match outcome {
        Outcome::Came(came) => {
            s.reason = None;
            came
        }
        Outcome::Passing(kind) => {
            s.reason = Some(kind);
            Came::Idle
        }
        Outcome::Copy { may_create } => {
            inner.table.copying(&follow.follower, shard);
            // ALLOC: one entry a shard waiting for a copy, bounded by the shards held.
            inner
                .waiting
                .push_back((Arc::clone(follow), shard, may_create));
            return Then::Nothing;
        }
        Outcome::Ended => {
            drop_same(inner, follow);
            return Then::Ended;
        }
        Outcome::Failed(why, text) => {
            drop_same(inner, follow);
            return Then::Failed(generation, why, text);
        }
    };
    let reason = held.reason();
    let then = if reason.map(|(_, text)| text) == held.written.as_deref() {
        Then::Nothing
    } else {
        // ALLOC: one reason a change of the reason's kind.
        held.written = reason.map(|(_, text)| text.to_owned());
        Then::Reason(generation, reason.map(|(why, text)| (why, text.to_owned())))
    };
    let waits = (tuning.poll, tuning.idle_max);
    inner
        .table
        .after((&follow.follower, shard), came, now, waits);
    then
}

/// Whether `a` and `b` are the same follow: one start into one follower,
/// at one epoch (a resumed follow is held afresh).
pub(super) fn same_follow(a: &Follow, b: &Follow) -> bool {
    a.follower == b.follower
        && a.follower_uuid == b.follower_uuid
        && a.started_millis == b.started_millis
        && a.epoch == b.epoch
}

/// Drops the follow held for `follow`'s follower when it is that follow,
/// giving back what it was counted at: whether it was held.
pub(super) fn drop_same(inner: &mut Inner, follow: &Follow) -> bool {
    let same = inner
        .table
        .get_mut(&follow.follower)
        .is_some_and(|held| same_follow(&held.follow, follow));
    if !same {
        return false;
    }
    if let Some(held) = inner.table.drop_follow(&follow.follower)
        && let Some(reserved) = &mut inner.reserved
    {
        let bytes = Table::bytes_of(&held.follow);
        reserved.shrink(bytes.min(reserved.bytes()));
    }
    true
}

#[cfg(test)]
#[path = "settle_tests.rs"]
mod tests;
