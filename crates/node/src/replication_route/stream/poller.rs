//! The leader poller (docs/specs/replication AC-23): the node that ranks
//! first for `replication-leader-<alias>-<bucket>` answers the other nodes'
//! asks for a shared leader bucket from one read of its manifest, made at
//! most once a poll interval, so K follower nodes of one bucket cost one
//! GET an interval rather than K.
//!
//! It keeps no timer of its own: a bucket is read only when an ask finds
//! its read older than `serverless.replication.poll_millis`, or older than
//! a read the asker has seen; a bucket nobody asked about for twice
//! `serverless.replication.idle_max_millis` is dropped at the next ask or
//! the stream worker's next round. An answer carries only the members whose
//! commit is not the one the asker saw, up to [`ANSWER_CAP_BYTES`]; past
//! it, while another ask reads the bucket, or when the poller cannot read
//! it, the asker reads the bucket itself.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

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
/// The shortest time between two reads of one bucket that asks found
/// behind what their askers had seen: an asker cannot make the poller read
/// more often than this.
const MIN_REREAD_MILLIS: u64 = 1_000;

/// Whether an ask waits for a read another ask is making.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wait {
    /// Never: a transport worker answering another node's ask.
    Never,
    /// Waits, then answers from that read: the poller's own ask, on its
    /// stream worker, which would otherwise read the bucket a second time.
    ForRead,
}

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

/// A read register, with the memory its bytes are counted at.
struct Kept {
    bucket: LeaderBucket,
    _kept: Detached,
    /// An answer from it passed the cap: its askers read for themselves,
    /// so a newer generation they saw does not make the poller read again
    /// before the interval ends.
    over_cap: AtomicBool,
}

/// One leader bucket's last read.
struct Cached {
    /// When it was read, and the settings it resolved the remote from.
    read: Option<(u64, Arc<Snapshot>)>,
    /// What the read found: the register, `None` when the bucket has no
    /// manifest, or why it could not be read. A failed read is kept for the
    /// interval too: askers read for themselves meanwhile.
    found: Result<Option<Arc<Kept>>, String>,
}

impl Default for Cached {
    fn default() -> Self {
        Self {
            read: None,
            found: Ok(None),
        }
    }
}

impl Polled {
    fn lock(&self) -> MutexGuard<'_, Buckets> {
        self.buckets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops the buckets not asked about since `idle` before `now`, and
    /// the memory their reads hold.
    pub(super) fn prune(&self, now: u64, idle: u64) {
        self.lock()
            .retain(|_, (asked, _)| now.saturating_sub(*asked) <= idle);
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
    /// Answers another node's `ask` from the bucket's last read; see
    /// [`Self::poll_answer`]. A transport worker never waits on another
    /// ask's read: while one reads, the asker is told to read itself.
    pub(crate) fn leader_poll(&self, ask: &LeaderPollRequest) -> LeaderPollResponse {
        self.poll_answer(ask, Wait::Never).0
    }

    /// Answers `ask` from the bucket's last read, reading it first when
    /// that read is older than the poll interval, was resolved from other
    /// settings, or is older than one the asker saw; and whether it read.
    /// With [`Wait::ForRead`] an ask that finds another reading waits for
    /// that read and is answered from it, rather than reading again.
    pub(super) fn poll_answer(
        &self,
        ask: &LeaderPollRequest,
        wait: Wait,
    ) -> (LeaderPollResponse, bool) {
        let tuning = self.tuning();
        if let Err(why) = refusal(ask, self.enabled && tuning.leader_poller) {
            return (read_yourself(why), false);
        }
        let Some(current) = self.role.migration_nudges().settings() else {
            return (
                read_yourself("the poller has not read the cluster settings"),
                false,
            );
        };
        // An alias this node cannot resolve takes no room.
        let Some((_, leader, base)) = self.leader(&ask.alias) else {
            return (read_yourself("the poller cannot resolve the remote"), false);
        };
        let key = (ask.alias.clone(), ask.bucket.clone());
        let now = crate::clock::now_millis();
        let idle = tuning.idle_max.saturating_mul(2);
        let Some(cached) = self.stream.polled.slot(key, now, idle) else {
            return (read_yourself("the poller holds its most buckets"), false);
        };
        let Some(mut cached) = take(&cached, wait) else {
            return (read_yourself(BUSY), false);
        };
        let read = must_read(&cached, &current, now, (tuning.poll, ask.min_generation));
        if read {
            // The last read's bytes go before the next is reserved.
            cached.found = Ok(None);
            let copy =
                oss_meta::FollowCopy::new(leader, &base, Arc::clone(&self.store), &self.base);
            cached.found = self
                .read_leader(&copy, &ask.bucket)
                .map(|r| r.map(Arc::new));
            cached.read = Some((crate::clock::now_millis(), current));
        }
        let found = cached.found.clone();
        drop(cached);
        let answer = match found {
            Ok(kept) => {
                let read = kept.as_deref().map(|k| &k.bucket);
                let answer = from_read(read, ask);
                let current = generation_of(read) >= ask.min_generation;
                if let (Some(kept), LeaderPollResponse::ReadYourself(_), true) =
                    (&kept, &answer, current)
                {
                    kept.over_cap.store(true, Ordering::Relaxed);
                }
                answer
            }
            Err(why) => read_yourself(&why),
        };
        (answer, read)
    }

    /// Reads `bucket` through `copy`, the register's bytes reserved before
    /// they are kept.
    fn read_leader(
        &self,
        copy: &oss_meta::FollowCopy,
        bucket: &str,
    ) -> Result<Option<Kept>, String> {
        let mut scratch = Detached::new(self.budget.clone());
        scratch
            .reserve(step::MANIFEST_BYTES)
            .map_err(|_| "the poller has no memory to read the bucket".to_owned())?;
        // ALLOC: one register buffer a read, at most one a bucket a poll interval, reserved above.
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
        let bucket = LeaderBucket::of(bytes, generation).map_err(|e| e.to_string())?;
        Ok(Some(Kept {
            bucket,
            _kept: kept,
            over_cap: AtomicBool::new(false),
        }))
    }
}

/// `cached`, locked; `None` while another ask reads it and `wait` is
/// [`Wait::Never`].
fn take(cached: &Mutex<Cached>, wait: Wait) -> Option<MutexGuard<'_, Cached>> {
    match cached.try_lock() {
        Ok(cached) => Some(cached),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => match wait {
            Wait::ForRead => Some(cached.lock().unwrap_or_else(PoisonError::into_inner)),
            Wait::Never => None,
        },
    }
}

/// Why `ask` is not answered from a read here, if it is not: the poller is
/// off (`on` false), the ask names more members than a bucket holds, or
/// its bucket is no bucket id.
fn refusal(ask: &LeaderPollRequest, on: bool) -> Result<(), &'static str> {
    if !on {
        return Err("the leader poller is off on the poller");
    }
    if ask.members.len() > MAX_ASKED {
        return Err("the ask names more members than a bucket holds");
    }
    if oss_format::bucket_manifest_key("", &ask.bucket).is_err() {
        return Err("the ask names no bucket");
    }
    Ok(())
}

/// Whether `cached` is read again at `now`: never read, read with other
/// settings, older than `poll`, or at least [`MIN_REREAD_MILLIS`] old and
/// of a generation below the `floor` an asker saw, unless an answer from it
/// already sent its askers to read.
fn must_read(
    cached: &Cached,
    current: &Arc<Snapshot>,
    now: u64,
    (poll, floor): (u64, u64),
) -> bool {
    let Some((at, snapshot)) = &cached.read else {
        return true;
    };
    let age = now.saturating_sub(*at);
    if !Arc::ptr_eq(snapshot, current) || age >= poll {
        return true;
    }
    let behind = match &cached.found {
        Ok(Some(kept)) if kept.over_cap.load(Ordering::Relaxed) => false,
        Ok(kept) => generation_of(kept.as_deref().map(|k| &k.bucket)) < floor,
        Err(_) => false,
    };
    behind && age >= MIN_REREAD_MILLIS
}

/// The generation `read` was made at, 0 for a bucket with no manifest.
fn generation_of(read: Option<&LeaderBucket>) -> u64 {
    read.map_or(0, LeaderBucket::generation)
}

/// The answer to `ask` from `read`: none from a read older than one the
/// asker saw.
fn from_read(read: Option<&LeaderBucket>, ask: &LeaderPollRequest) -> LeaderPollResponse {
    if generation_of(read) < ask.min_generation {
        return read_yourself("the poller's read is older than the asker's");
    }
    answer(read, &ask.bucket, &ask.members, ANSWER_CAP_BYTES)
}

/// Why a poller tells an asker to read for itself while its own read of
/// the bucket runs: the asker's read is the price of never waiting.
pub(super) const BUSY: &str = "the poller is reading the bucket";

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
    let generation = generation_of(read);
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
