//! The leader poller (docs/specs/replication AC-23): the node that ranks
//! first for `replication-leader-<alias>-<bucket>` answers the other nodes'
//! asks for a shared leader bucket from one read of its manifest, made at
//! most once a poll interval, so K follower nodes of one bucket cost one
//! GET an interval rather than K.
//!
//! It keeps no timer: a bucket is read only when an ask finds its read
//! older than `serverless.replication.poll_millis`, and a bucket nobody
//! asked about for twice `serverless.replication.idle_max_millis` is
//! dropped at the next ask. An answer carries only the members whose
//! commit is not the one the asker saw, up to [`ANSWER_CAP_BYTES`]; past
//! it, or when the poller cannot read the bucket, the asker reads the
//! bucket itself.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use oss_meta::{LeaderBucket, NOT_A_MEMBER, RestoreError, commit_digest};
use oss_transport::actions::leader_poll::{Asked, LeaderPollRequest, LeaderPollResponse, Member};
use oss_types::settings::Snapshot;

use super::super::ReplicationService;
use super::step;
use crate::doc_route::scratch::{Detached, Scratch};

/// The most leader buckets one node keeps a read of; an ask for another
/// past it is told to read the bucket itself.
const MAX_BUCKETS: usize = 1_024;
/// The most members one ask may name: a bucket's manifest holds at most
/// this many.
const MAX_ASKED: usize = 1_024;
/// The most commit bytes one answer carries.
pub(crate) const ANSWER_CAP_BYTES: usize = 1 << 20;

/// A leader bucket: the remote's alias and the bucket's id.
type Key = (String, String);

/// Each bucket kept, with when it was last asked about, and its read.
type Buckets = HashMap<Key, (u64, Arc<Mutex<Cached>>)>;

/// What the poller keeps, behind one lock: each bucket with when it was
/// last asked about.
#[derive(Default)]
pub(crate) struct Polled {
    buckets: Mutex<Buckets>,
}

/// One leader bucket's last read.
struct Cached {
    /// When it was read, and the settings it resolved the remote from.
    read: Option<(u64, Arc<Snapshot>)>,
    /// What the read found: the register, `None` when the bucket has no
    /// manifest, or why it could not be read.
    found: Result<Option<LeaderBucket>, String>,
    /// The memory the register's bytes are counted at.
    kept: Option<Detached>,
}

impl Default for Cached {
    fn default() -> Self {
        Self {
            read: None,
            found: Ok(None),
            kept: None,
        }
    }
}

impl Polled {
    fn lock(&self) -> MutexGuard<'_, Buckets> {
        self.buckets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bucket `key`'s read, asked about at `now`; buckets not asked about
    /// since `idle` before it are dropped first. `None` when the poller
    /// holds its most buckets.
    fn slot(&self, key: Key, now: u64, idle: u64) -> Option<Arc<Mutex<Cached>>> {
        let mut buckets = self.lock();
        buckets.retain(|_, (asked, _)| now.saturating_sub(*asked) <= idle);
        if let Some((asked, cached)) = buckets.get_mut(&key) {
            *asked = now;
            return Some(Arc::clone(cached));
        }
        if buckets.len() >= MAX_BUCKETS {
            return None;
        }
        let cached = Arc::new(Mutex::new(Cached::default()));
        // ALLOC: one entry a leader bucket asked about, at most MAX_BUCKETS.
        buckets.insert(key, (now, Arc::clone(&cached)));
        Some(cached)
    }

    /// The buckets kept, for tests.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }
}

impl ReplicationService {
    /// Answers `ask` from the bucket's last read, reading it first when
    /// that read is older than the poll interval or was resolved from
    /// other settings.
    pub(crate) fn leader_poll(&self, ask: &LeaderPollRequest) -> LeaderPollResponse {
        if !self.enabled {
            return read_yourself("replication is off on the poller");
        }
        if ask.members.len() > MAX_ASKED {
            return read_yourself("the ask names more members than a bucket holds");
        }
        let tuning = self.tuning();
        let now = crate::clock::now_millis();
        let key = (ask.alias.clone(), ask.bucket.clone());
        let idle = tuning.idle_max.saturating_mul(2);
        let Some(cached) = self.stream.polled.slot(key, now, idle) else {
            return read_yourself("the poller holds its most buckets");
        };
        // Held across the read: asks of one bucket at once wait for one GET.
        let mut cached = cached.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(current) = self.role.migration_nudges().settings() else {
            return read_yourself("the poller has not read the cluster settings");
        };
        if stale(cached.read.as_ref(), &current, now, tuning.poll) {
            self.poll_read(&mut cached, &ask.alias, &ask.bucket);
            cached.read = Some((now, current));
        }
        match &cached.found {
            Ok(read) => answer(read.as_ref(), &ask.bucket, &ask.members, ANSWER_CAP_BYTES),
            Err(why) => read_yourself(why),
        }
    }

    /// Reads `bucket` of remote `alias` into `cached`, the register's bytes
    /// reserved before they are kept.
    fn poll_read(&self, cached: &mut Cached, alias: &str, bucket: &str) {
        // The last read's bytes go before the next is reserved.
        cached.found = Ok(None);
        cached.kept = None;
        match self.read_leader(alias, bucket) {
            Ok(Some((read, kept))) => {
                cached.found = Ok(Some(read));
                cached.kept = Some(kept);
            }
            Ok(None) => {}
            Err(why) => cached.found = Err(why),
        }
    }

    fn read_leader(
        &self,
        alias: &str,
        bucket: &str,
    ) -> Result<Option<(LeaderBucket, Detached)>, String> {
        let (_, leader, base) = self
            .leader(alias)
            .ok_or_else(|| "the poller cannot resolve the remote".to_owned())?;
        let copy = oss_meta::FollowCopy::new(leader, &base, Arc::clone(&self.store), &self.base);
        let mut scratch = Detached::new(self.budget.clone());
        scratch
            .reserve(step::MANIFEST_BYTES)
            .map_err(|_| "the poller has no memory to read the bucket".to_owned())?;
        // ALLOC: one register buffer an interval's read, reserved above.
        let mut buf = vec![0u8; step::MANIFEST_BYTES];
        let Some((len, generation)) = copy
            .read_leader_bucket(bucket, &mut buf)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let bytes = buf.get(..len).unwrap_or_default();
        let mut kept = Detached::new(self.budget.clone());
        kept.reserve(LeaderBucket::kept_length(bytes))
            .map_err(|_| "the poller has no memory to keep the bucket".to_owned())?;
        let read = LeaderBucket::of(bytes, generation).map_err(|e| e.to_string())?;
        Ok(Some((read, kept)))
    }
}

/// Whether a read made at `read` must be made again at `now`: none yet,
/// another settings snapshot, or older than `poll`.
fn stale(
    read: Option<&(u64, Arc<Snapshot>)>,
    current: &Arc<Snapshot>,
    now: u64,
    poll: u64,
) -> bool {
    read.is_none_or(|(at, snapshot)| {
        !Arc::ptr_eq(snapshot, current) || now.saturating_sub(*at) >= poll
    })
}

fn read_yourself(why: &str) -> LeaderPollResponse {
    // ALLOC: one reason an answer.
    LeaderPollResponse::ReadYourself(why.to_owned())
}

/// The answer to `asked` from `read` of `bucket` (`None`: no manifest):
/// each member whose commit is not the one seen, or the word to read the
/// bucket once their commits pass `cap` bytes.
fn answer(
    read: Option<&LeaderBucket>,
    bucket: &str,
    asked: &[Asked],
    cap: usize,
) -> LeaderPollResponse {
    let generation = read.map_or(0, LeaderBucket::generation);
    // ALLOC: one entry a member asked about, at most MAX_ASKED.
    let mut members = Vec::with_capacity(asked.len());
    let mut bytes = 0usize;
    for ask in asked {
        let found = read.map_or(Ok(None), |r| r.commit_of(bucket, &ask.uuid));
        let member = match found {
            Ok(Some((commit, _))) => {
                if ask.seen == Some(commit_digest(&commit)) {
                    continue;
                }
                bytes = bytes.saturating_add(commit.len());
                if bytes > cap {
                    return read_yourself("the changed commits pass the answer's cap");
                }
                // ALLOC: one commit a member that moved, at most ANSWER_CAP_BYTES in all.
                Member::Commit(commit)
            }
            Ok(None) => Member::NoCommit,
            Err(RestoreError::Unsupported(why)) if why == NOT_A_MEMBER => Member::NotAMember,
            Err(e) => Member::Unreadable(e.to_string()),
        };
        // ALLOC: one uuid a member answered.
        members.push((ask.uuid.clone(), member));
    }
    LeaderPollResponse::Changed {
        generation,
        members,
    }
}

#[cfg(test)]
#[path = "poller_tests.rs"]
mod tests;
