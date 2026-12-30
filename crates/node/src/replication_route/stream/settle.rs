//! What the worker does with a step's outcome (docs/specs/replication
//! AC-18 to AC-20): schedules the shard again, hands it to a copy, or
//! drops the follow; and writes the follow's record only when its reason
//! changes kind, or when it ends.

use std::sync::Arc;

use oss_meta::Seen;

use super::super::ReplicationService;
use super::held::{Came, Table};
use super::step::{Job, Outcome};
use super::{Inner, Tuning};
use crate::writer::migrate::follow::{Follow, State};

/// A record write a settled step asks for, done outside the lock.
struct Write {
    state: State,
    reason: Option<String>,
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
        let write = {
            let mut inner = self.stream.lock();
            settle_held(&mut inner, (follow, shard), outcome, seen, (now, tuning))
        };
        match write {
            Some((Some(write), generation, ended)) => {
                self.write_follow(follow, generation, write, ended);
            }
            Some((None, _, true)) => self.role.follow_ended(&follow.follower_uuid),
            _ => {}
        }
        self.pump(tuning);
    }

    /// Writes `follow`'s record as `write` asks, from `generation`, and
    /// keeps the generation written; a follow that `ended`, or that the
    /// write finds no longer this one, is dropped and its janitor told.
    fn write_follow(&self, follow: &Arc<Follow>, generation: u64, write: Write, ended: bool) {
        let written = self.rewrite(follow, generation, write.state, write.reason);
        let mut inner = self.stream.lock();
        match written {
            Ok(Some(at)) if !ended => {
                if let Some(held) = inner.table.get_mut(&follow.follower)
                    && Arc::ptr_eq(&held.follow, follow)
                {
                    held.generation = at;
                }
            }
            Ok(_) => {
                let dropped = drop_same(&mut inner, follow);
                drop(inner);
                if dropped || ended {
                    self.role.follow_ended(&follow.follower_uuid);
                }
            }
            Err(e) => {
                drop(inner);
                oss_obs::warn!(
                    "replication record not written",
                    index = follow.follower.as_str(),
                    reason = e.as_str()
                );
                if ended {
                    self.role.follow_ended(&follow.follower_uuid);
                }
            }
        }
    }

    /// Starts copies of the shards waiting, while fewer than `max_copies`
    /// run.
    pub(super) fn pump(self: &Arc<Self>, tuning: &Tuning) {
        loop {
            let job = {
                let mut inner = self.stream.lock();
                if inner.copies >= tuning.copies {
                    return;
                }
                let Some((follower, shard, may_create)) = inner.waiting.pop_front() else {
                    return;
                };
                let Some(held) = inner.table.get_mut(&follower) else {
                    continue;
                };
                let Some(copy) = held.copy.clone() else {
                    continue;
                };
                let job = Job {
                    follow: Arc::clone(&held.follow),
                    copy,
                    shard,
                    seen: Seen::default(),
                };
                inner.copies = inner.copies.saturating_add(1);
                (job, may_create)
            };
            let me = Arc::clone(self);
            let tuning = *tuning;
            let (job, may_create) = job;
            let (follower, shard) = (job.follow.follower.clone(), job.shard);
            let spawned = std::thread::Builder::new()
                .name("oss-replication-copy".to_owned())
                .spawn(move || {
                    let (outcome, seen) = me.copy_step(&job, may_create);
                    me.copy_done();
                    me.settle(&job.follow, job.shard, outcome, seen, &me.tuning());
                });
            if spawned.is_err() {
                self.copy_done();
                let mut inner = self.stream.lock();
                let now = crate::clock::now_millis();
                inner.table.after(
                    (&follower, shard),
                    Came::Idle,
                    now,
                    (tuning.poll, tuning.idle_max),
                );
                return;
            }
        }
    }

    fn copy_done(&self) {
        let mut inner = self.stream.lock();
        inner.copies = inner.copies.saturating_sub(1);
    }
}

/// Settles a step under the lock: the record write it asks for, if any,
/// with the generation to write from, and whether the follow ended.
fn settle_held(
    inner: &mut Inner,
    (follow, shard): (&Arc<Follow>, u32),
    outcome: Outcome,
    seen: Seen,
    (now, tuning): (u64, &Tuning),
) -> Option<(Option<Write>, u64, bool)> {
    let held = inner.table.get_mut(&follow.follower)?;
    if !Arc::ptr_eq(&held.follow, follow) && !same_follow(&held.follow, follow) {
        return None;
    }
    if let Some(s) = held.shards.get_mut(usize::try_from(shard).ok()?) {
        s.seen = seen;
    }
    let generation = held.generation;
    let waits = (tuning.poll, tuning.idle_max);
    let at = (follow.follower.as_str(), shard);
    match outcome {
        Outcome::Came(came) => {
            let cleared = came == Came::Landed && held.reason.take().is_some();
            inner.table.after(at, came, now, waits);
            cleared.then_some((
                Some(Write {
                    state: State::Syncing,
                    reason: None,
                }),
                generation,
                false,
            ))
        }
        Outcome::Copy { may_create } => {
            inner.table.copying(at.0, shard);
            // ALLOC: one entry a shard waiting for a copy, bounded by the shards held.
            inner
                .waiting
                .push_back((follow.follower.clone(), shard, may_create));
            None
        }
        Outcome::Passing(kind) => {
            let changed = held.reason != Some(kind);
            held.reason = Some(kind);
            inner.table.after(at, Came::Idle, now, waits);
            changed.then_some((
                Some(Write {
                    state: State::Syncing,
                    // ALLOC: one reason a change of kind.
                    reason: Some(kind.to_owned()),
                }),
                generation,
                false,
            ))
        }
        Outcome::Ended => {
            drop_same(inner, follow);
            Some((None, generation, true))
        }
        Outcome::Failed(why) => {
            drop_same(inner, follow);
            Some((
                Some(Write {
                    state: State::Failed,
                    reason: Some(why),
                }),
                generation,
                true,
            ))
        }
    }
}

/// Whether `a` and `b` are the same follow: one start into one follower.
pub(super) fn same_follow(a: &Follow, b: &Follow) -> bool {
    a.follower == b.follower
        && a.follower_uuid == b.follower_uuid
        && a.started_millis == b.started_millis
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
