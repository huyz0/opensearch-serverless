//! What a node serving follows holds of them: each follow's record, and for
//! each of its shards what its last step saw and when it is due again;
//! the queue of shards by due time; and the budget polls draw on. Nothing
//! here reads or writes the store.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::sync::Arc;

use oss_meta::{FollowCopy, Seen};
use oss_types::settings::Snapshot;

use crate::writer::migrate::follow::Follow;

/// The bytes a held follow is counted at beside its names: its record and
/// map entry.
const FOLLOW_BYTES: usize = 512;
/// The bytes a held shard is counted at: its schedule and queue entry.
const SHARD_BYTES: usize = 96;

/// One followed shard's schedule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Shard {
    /// What its last step read, for the next.
    pub(super) seen: Seen,
    /// The wait after its last step, doubled by each step that landed
    /// nothing.
    pub(super) wait: u64,
    /// When it is next read, in milliseconds since the epoch.
    pub(super) due: u64,
    /// A copy of it runs: it is not polled meanwhile.
    pub(super) copying: bool,
    /// The kind of the failure that may pass its last step met.
    pub(super) reason: Option<super::step::kind::Kind>,
    /// The due time of its one live queue entry, if it has one: a step
    /// that moves its due later leaves that entry to be put back at the
    /// new time when it comes up, so a shard has one live entry.
    pub(super) queued: Option<u64>,
    /// Busy answers in a row from its leader bucket's poller since its
    /// last step, each putting it back [`BUSY_PAUSE_MILLIS`] later.
    pub(super) busy: usize,
}

/// One follow a node serves.
pub(super) struct Held {
    pub(super) follow: Arc<Follow>,
    /// The copy of its leader into it, with the settings snapshot its
    /// remote was resolved from: built again once the snapshot changes.
    pub(super) copy: Option<(Arc<Snapshot>, Arc<FollowCopy>)>,
    /// The record's generation as last read or written.
    pub(super) generation: u64,
    /// The registry bucket its entry is in.
    pub(super) bucket: u32,
    pub(super) shards: Vec<Shard>,
    /// The reason its record holds, as last read or written.
    pub(super) written: Option<String>,
    /// When it was taken on, last landed a step, or last had its leader
    /// checked: a follow that lands nothing for `leader_check_millis` after
    /// it has its leader's descriptor read.
    pub(super) leader_at: u64,
    /// One of its shards found no leader commit since it was taken on,
    /// and its leader was checked for it.
    pub(super) no_commit_checked: bool,
    /// Steps in a row that found its leader not a member of the bucket
    /// while the leader's descriptor named no other place, or could not be
    /// read: retried a few times before the follow pauses.
    pub(super) not_member: u8,
}

/// How many busy answers in a row a follow waits out before it reads its
/// leader bucket itself: the poller's read in flight usually answers it
/// within a few pauses, where a read here is one more GET of the bucket.
pub(super) const BUSY_TRIES: usize = 8;
/// How long a shard told its poller is busy waits before it asks again,
/// back in the queue: the worker polls other shards meanwhile.
pub(super) const BUSY_PAUSE_MILLIS: u64 = 100;

impl Held {
    /// The reason its record should hold: the kind of the first shard's
    /// failure that may pass, or none when every shard's last step passed.
    pub(super) fn reason(&self) -> Option<super::step::kind::Kind> {
        self.shards.iter().find_map(|s| s.reason)
    }
}

/// What a step of a shard came to, for its schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Came {
    /// It landed: read again after the poll wait.
    Landed,
    /// Nothing to land, or a failure that may pass: wait twice as long.
    Idle,
}

/// The follows a node serves, and their queue.
#[derive(Default)]
pub(super) struct Table {
    follows: HashMap<String, Held>,
    /// `(due, follower, shard)`, earliest first; an entry whose due time is
    /// no longer its shard's is stale and skipped.
    queue: BinaryHeap<Reverse<(u64, String, u32)>>,
    /// The followers held of each registry bucket served.
    buckets: BTreeMap<u32, BTreeSet<String>>,
    /// The followers held of each leader bucket, by remote and bucket: one
    /// read of the bucket steps them all.
    leaders: BTreeMap<(String, String), BTreeSet<String>>,
    shards: usize,
}

impl Table {
    /// The shards held.
    pub(super) fn shards(&self) -> usize {
        self.shards
    }

    /// The bytes `follow` is counted at while held.
    pub(super) fn bytes_of(follow: &Follow) -> usize {
        let shards = usize::try_from(follow.shards).unwrap_or(usize::MAX);
        FOLLOW_BYTES
            .saturating_add(follow.follower.len().saturating_mul(4))
            .saturating_add(shards.saturating_mul(SHARD_BYTES))
    }

    /// The follow held for `follower`.
    pub(super) fn get_mut(&mut self, follower: &str) -> Option<&mut Held> {
        self.follows.get_mut(follower)
    }

    /// The followers held of bucket `bucket`.
    pub(super) fn of_bucket(&self, bucket: u32) -> Vec<String> {
        self.buckets
            .get(&bucket)
            // ALLOC: one name a follow of the bucket, bounded by the held cap.
            .map(|names| names.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The followers held of `follower`'s leader bucket other than it whose
    /// shard is not copying, with what their last step saw. Each is given
    /// `follower`'s copy of the leader: one remote and bucket, one copy.
    /// A follow backing off a failure that may pass keeps its own time.
    pub(super) fn bucket_mates(&mut self, follower: &str, now: u64) -> Vec<(Arc<Follow>, Seen)> {
        let Some(held) = self.follows.get(follower) else {
            return Vec::new();
        };
        let copy = held.copy.clone();
        let Some(names) = leader_key(&held.follow).and_then(|key| self.leaders.get(&key)) else {
            return Vec::new();
        };
        let mut mates = Vec::new();
        for name in names.iter().filter(|name| name.as_str() != follower) {
            let Some(held) = self.follows.get_mut(name) else {
                continue;
            };
            let Some(shard) = held
                .shards
                .first()
                .filter(|s| !s.copying && (s.reason.is_none() || s.due <= now))
            else {
                continue;
            };
            // ALLOC: one entry a held follow of the bucket, at most the held cap.
            mates.push((Arc::clone(&held.follow), shard.seen));
            if copy.is_some() {
                held.copy.clone_from(&copy);
            }
        }
        mates
    }

    /// Holds `follow`, its shards all due at `now`, or replaces the one held
    /// for its follower, keeping the schedule of a follow with the same
    /// uuid and start. The caller has checked the cap.
    pub(super) fn hold(&mut self, follow: Arc<Follow>, generation: u64, bucket: u32, now: u64) {
        let same = self.follows.get(&follow.follower).is_some_and(|h| {
            h.follow.follower_uuid == follow.follower_uuid
                && h.follow.started_millis == follow.started_millis
                && h.shards.len() == usize::try_from(follow.shards).unwrap_or(0)
        });
        if same {
            if let Some(held) = self.follows.get_mut(&follow.follower) {
                let (was, now_key) = (leader_key(&held.follow), leader_key(&follow));
                if was != now_key {
                    if let Some(names) = was.and_then(|k| self.leaders.get_mut(&k)) {
                        names.remove(&follow.follower);
                    }
                    self.leaders.retain(|_, names| !names.is_empty());
                    // What a step saw of the old leader register says
                    // nothing of the new one, and its copy read the old.
                    for shard in &mut held.shards {
                        shard.seen = Seen::default();
                    }
                    held.copy = None;
                    held.no_commit_checked = false;
                    if let Some(key) = now_key {
                        // ALLOC: one name a held follow of a leader bucket.
                        self.leaders
                            .entry(key)
                            .or_default()
                            .insert(follow.follower.clone());
                    }
                }
                // ALLOC: one reason a record read that holds one.
                held.written = follow.reason.clone();
                held.follow = follow;
                held.generation = generation;
                held.bucket = bucket;
            }
            return;
        }
        self.drop_follow(&follow.follower);
        let count = usize::try_from(follow.shards).unwrap_or(0);
        // ALLOC: one schedule a shard of a held follow, under the held cap.
        let shards = vec![
            Shard {
                due: now,
                queued: Some(now),
                ..Shard::default()
            };
            count
        ];
        for shard in 0..follow.shards {
            // ALLOC: one queue entry a shard, under the held cap.
            self.queue
                .push(Reverse((now, follow.follower.clone(), shard)));
        }
        // ALLOC: one name a held follow.
        let name = follow.follower.clone();
        self.shards = self.shards.saturating_add(count);
        self.buckets
            .entry(bucket)
            .or_default()
            // ALLOC: one name a held follow.
            .insert(name.clone());
        if let Some(key) = leader_key(&follow) {
            // ALLOC: one name a held follow of a leader bucket.
            self.leaders.entry(key).or_default().insert(name.clone());
        }
        self.follows.insert(
            name,
            Held {
                // ALLOC: one reason a held record that holds one.
                written: follow.reason.clone(),
                follow,
                copy: None,
                generation,
                bucket,
                shards,
                leader_at: now,
                no_commit_checked: false,
                not_member: 0,
            },
        );
    }

    /// Drops the follow held for `follower`: what was held.
    pub(super) fn drop_follow(&mut self, follower: &str) -> Option<Held> {
        let held = self.follows.remove(follower)?;
        self.shards = self.shards.saturating_sub(held.shards.len());
        if let Some(names) = self.buckets.get_mut(&held.bucket) {
            names.remove(follower);
            if names.is_empty() {
                self.buckets.remove(&held.bucket);
            }
        }
        if let Some(key) = leader_key(&held.follow)
            && let Some(names) = self.leaders.get_mut(&key)
        {
            names.remove(follower);
            if names.is_empty() {
                self.leaders.remove(&key);
            }
        }
        // Its queue entries are stale now, and skipped when they come up.
        Some(held)
    }

    /// When the earliest shard is due.
    pub(super) fn next_due(&mut self) -> Option<u64> {
        self.skip_stale();
        self.queue.peek().map(|Reverse((due, _, _))| *due)
    }

    /// The earliest shard due at `now`, taken off the queue.
    pub(super) fn pop_due(&mut self, now: u64) -> Option<(String, u32)> {
        self.skip_stale();
        let Reverse((due, _, _)) = self.queue.peek()?;
        if *due > now {
            return None;
        }
        let Reverse((_, follower, shard)) = self.queue.pop()?;
        if let Some(s) = self.shard_mut(&follower, shard) {
            s.queued = None;
        }
        Some((follower, shard))
    }

    fn shard_mut(&mut self, follower: &str, shard: u32) -> Option<&mut Shard> {
        self.follows
            .get_mut(follower)?
            .shards
            .get_mut(usize::try_from(shard).ok()?)
    }

    /// Drops stale entries off the queue's head, and puts an entry whose
    /// shard's due moved later back at that time, until the head is live.
    fn skip_stale(&mut self) {
        while let Some(Reverse((due, follower, shard))) = self.queue.peek() {
            let (due, shard) = (*due, *shard);
            let Some(s) = self
                .follows
                .get_mut(follower)
                .and_then(|h| h.shards.get_mut(usize::try_from(shard).ok()?))
            else {
                self.queue.pop();
                continue;
            };
            if s.queued != Some(due) {
                self.queue.pop();
                continue;
            }
            if s.copying {
                s.queued = None;
                self.queue.pop();
                continue;
            }
            if s.due > due {
                s.queued = Some(s.due);
                let later = s.due;
                if let Some(Reverse((_, follower, _))) = self.queue.pop() {
                    // ALLOC: the entry popped, put back once.
                    self.queue.push(Reverse((later, follower, shard)));
                }
                continue;
            }
            return;
        }
    }

    /// The entries in the queue, stale ones included.
    #[cfg(test)]
    pub(super) fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Schedules `shard` of `follower` after a step that `came` to this,
    /// at `now`, with the poll wait `poll` and the ceiling `idle_max`.
    pub(super) fn after(
        &mut self,
        (follower, shard): (&str, u32),
        came: Came,
        now: u64,
        (poll, idle_max): (u64, u64),
    ) {
        let Some(held) = self.follows.get_mut(follower) else {
            return;
        };
        let Some(s) = held
            .shards
            .get_mut(usize::try_from(shard).unwrap_or(usize::MAX))
        else {
            return;
        };
        s.wait = match came {
            Came::Landed => poll,
            Came::Idle if s.wait == 0 => poll,
            Came::Idle => s.wait.saturating_mul(2).min(idle_max).max(poll),
        };
        s.due = now.saturating_add(s.wait);
        s.copying = false;
        s.busy = 0;
        // A live entry due no later stays, and is put back at the new due
        // when it comes up: one live entry a shard.
        if s.queued.is_some_and(|q| q <= s.due) {
            return;
        }
        s.queued = Some(s.due);
        self.queue
            // ALLOC: one queue entry a step, replacing the one popped.
            .push(Reverse((s.due, follower.to_owned(), shard)));
    }

    /// Puts `shard` of `follower`, whose bucket's poller answered that it
    /// is busy reading the bucket, back in the queue due a pause after
    /// `now`, its backoff wait left as it was: whether it was, `false` once [`BUSY_TRIES`] busy
    /// answers came since its last step (the count starts again) or it is
    /// not held. A step, its own or a mate's from one read, ends the count.
    pub(super) fn busy_again(&mut self, (follower, shard): (&str, u32), now: u64) -> bool {
        let Some(s) = self.shard_mut(follower, shard) else {
            return false;
        };
        if s.busy >= BUSY_TRIES {
            s.busy = 0;
            return false;
        }
        s.busy = s.busy.saturating_add(1);
        s.due = now.saturating_add(BUSY_PAUSE_MILLIS);
        if s.queued.is_some_and(|q| q <= s.due) {
            return true;
        }
        let due = s.due;
        s.queued = Some(due);
        self.queue
            // ALLOC: one queue entry a busy answer, replacing the one popped.
            .push(Reverse((due, follower.to_owned(), shard)));
        true
    }

    /// Marks `shard` of `follower` copying, off the queue until
    /// [`Self::after`] schedules it.
    pub(super) fn copying(&mut self, follower: &str, shard: u32) {
        if let Some(s) = self
            .follows
            .get_mut(follower)
            .and_then(|h| h.shards.get_mut(usize::try_from(shard).ok()?))
        {
            s.copying = true;
        }
    }
}

/// The remote and leader bucket a follow of a bucket member reads.
fn leader_key(follow: &Follow) -> Option<(String, String)> {
    let bucket = follow.leader_bucket.as_ref()?;
    // ALLOC: one key a held follow of a leader bucket.
    Some((follow.leader_alias.clone(), bucket.clone()))
}

/// The requests a second polls may spend: a bucket of up to one second's
/// worth, refilled as time passes, drawn after each poll by what it cost,
/// and allowed one second's debt so a poll is never refused for its cost.
#[derive(Debug, Default)]
pub(super) struct Budget {
    /// Thousandths of a request in the bucket, below zero in debt.
    milli: i64,
    /// When it was last refilled, in milliseconds.
    at: u64,
}

impl Budget {
    /// Whether a poll may start at `now` with `rate` requests a second.
    pub(super) fn may_poll(&mut self, now: u64, rate: u64) -> bool {
        let rate = i64::try_from(rate).unwrap_or(i64::MAX);
        let elapsed = i64::try_from(now.saturating_sub(self.at)).unwrap_or(i64::MAX);
        self.at = now;
        // A request a second is a thousandth of one a millisecond.
        let full = rate.saturating_mul(1_000);
        self.milli = self
            .milli
            .saturating_add(elapsed.saturating_mul(rate))
            .min(full);
        self.milli > 0
    }

    /// Draws `requests` spent at `rate` requests a second.
    pub(super) fn spend(&mut self, requests: u64, rate: u64) {
        let full = i64::try_from(rate)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000);
        let cost = i64::try_from(requests)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000);
        self.milli = self.milli.saturating_sub(cost).max(full.saturating_neg());
    }

    /// When a poll may start next, at `rate` requests a second.
    pub(super) fn ready_at(&self, rate: u64) -> u64 {
        if self.milli > 0 {
            return self.at;
        }
        let rate = rate.max(1);
        let owed = u64::try_from(self.milli.saturating_neg()).unwrap_or(0);
        self.at
            .saturating_add(owed.checked_div(rate).unwrap_or(0))
            .saturating_add(1)
    }
}

#[cfg(test)]
#[path = "held_tests.rs"]
mod tests;
