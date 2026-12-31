//! The stream worker that keeps followers in step with their leaders
//! (docs/specs/replication AC-17 to AC-20).
//!
//! Each `replication-buckets/` bucket is served by the live member that
//! ranks first for `replication-bucket-<b>`; the server holds the follows
//! of its buckets that are `syncing`, and steps each of their shards on its
//! own schedule: one thread polls, earliest due first under a budget of
//! requests a second, and hands a shard with files to copy to a copy thread,
//! at most `max_copies` at once. See [`registry`] for how a server learns of
//! follows, and [`step`] for a step.

mod held;
mod leader;
mod poller;
mod pull;
mod registry;
mod settle;
pub(super) use settle::same_follow;
mod step;
mod step_bucket;
mod takeover;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_mem::Reservation;
use oss_types::settings::{Snapshot, Source};

use super::ReplicationService;
use super::settings::Tuning;
use crate::doc_route::scratch::{Detached, Scratch};
use held::{Budget, Table};

/// How often the worker checks that its service is still there, reading
/// nothing.
const LIVENESS_MILLIS: u64 = 5_000;
/// The most polls one round runs before it looks at nudges again.
const POLLS_A_ROUND: usize = 1_000;
/// The most nudged follows kept to read; past it every served bucket is
/// read again.
const MAX_NUDGED: usize = 4_096;
/// The wait before a bucket that could not be read is read again.
const BUCKET_RETRY_MILLIS: u64 = 5_000;

/// What the worker holds, behind one lock.
#[derive(Default)]
struct Inner {
    table: Table,
    budget: Budget,
    /// The registry buckets served, each with whether its last read found
    /// an active follow.
    served: BTreeMap<u32, bool>,
    /// The registry's bucket count, once read.
    count: Option<u32>,
    /// The live members changed since the last round.
    members: bool,
    /// Follows a nudge named, to read.
    nudged: BTreeSet<String>,
    /// Nudges overflowed: read every served bucket, those with no follow
    /// too.
    reread: bool,
    /// When the members are judged again after the registry's count could
    /// not be read.
    own_at: Option<u64>,
    /// Buckets whose read failed, read again at `retry_at`.
    retry: BTreeSet<u32>,
    retry_at: u64,
    /// When the served buckets with follows were last read: the next read
    /// is `registry_read_millis` after it, by the settings read each round,
    /// so a lowered setting takes effect at once.
    registry_read_at: u64,
    /// Copies running, and shards waiting for one, with whether each may
    /// make the follower's first manifest.
    copies: usize,
    waiting: VecDeque<(Arc<super::Follow>, u32, bool)>,
    /// The memory the held follows are counted at.
    reserved: Option<Reservation>,
    /// Something changed since the worker last looked: it does not wait.
    woken: bool,
    /// Follows in their first copy on another node, each with its bucket
    /// and when it is looked at again (`u64::MAX`: once the members change).
    first_copies: BTreeMap<String, takeover::Waiting>,
}

/// The worker's state, shared by its thread, its copies and its nudges.
#[derive(Default)]
pub(crate) struct Stream {
    inner: Mutex<Inner>,
    wake: Condvar,
    /// Each remote's store and base, with the settings snapshot it was
    /// resolved from: resolved again once the snapshot changes.
    leaders: Mutex<HashMap<String, Leader>>,
    /// The leader buckets this node answers other nodes' asks for.
    polled: poller::Polled,
    /// The leader pollers this node could not ask lately.
    unreached: pull::Unreached,
}

/// A resolved remote.
type Leader = (Arc<Snapshot>, Arc<dyn BlobStore>, String);

impl Stream {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the worker, or has its next wait not wait. Called with the
    /// lock not held.
    fn poke(&self) {
        self.lock().woken = true;
        self.wake.notify_all();
    }

    /// Tells the worker the follow into `follower` started, stopped or
    /// moved on.
    pub(crate) fn nudged(&self, follower: &str) {
        let mut inner = self.lock();
        if inner.nudged.len() < MAX_NUDGED {
            // ALLOC: one name a nudge, at most MAX_NUDGED.
            inner.nudged.insert(follower.to_owned());
        } else {
            inner.reread = true;
        }
        drop(inner);
        self.poke();
    }

    /// Tells the worker the live members changed.
    fn members_changed(&self) {
        self.lock().members = true;
        self.poke();
    }
}

/// Starts `service`'s worker: told of member changes and nudges, it runs
/// on a thread of its own, and ends once its service is gone.
pub(super) fn start(service: &Arc<ReplicationService>) {
    let stream = Arc::clone(&service.stream);
    let told = Arc::clone(&stream);
    service
        .role
        .migration_nudges()
        .set_follow(Box::new(move |follower: &str| told.nudged(follower)));
    let asked = Arc::downgrade(service);
    service
        .role
        .migration_nudges()
        .set_leader_poll(Box::new(move |ask| match asked.upgrade() {
            Some(service) => service.leader_poll(ask),
            None => oss_transport::actions::leader_poll::LeaderPollResponse::ReadYourself(
                // ALLOC: one reason an answer, once the service is gone.
                "replication is not running on the poller".to_owned(),
            ),
        }));
    if let Some(fleet) = &service.fleet {
        let watched = Arc::downgrade(&stream);
        // Told only when the live processes change, not at each renewal.
        fleet.watch(Box::new(move |_, _| {
            if let Some(stream) = watched.upgrade() {
                stream.members_changed();
            }
        }));
        // Members already known when the worker starts are its first view.
        if !fleet.get().is_empty() {
            stream.members_changed();
        }
    }
    let weak = Arc::downgrade(service);
    let spawned = std::thread::Builder::new()
        .name("oss-replication-stream".to_owned())
        .spawn(move || work(&weak, &stream));
    if let Err(e) = spawned {
        oss_obs::warn!(
            "replication stream worker not started",
            reason = e.to_string().as_str()
        );
    }
}

/// Runs rounds until the service is gone.
fn work(service: &Weak<ReplicationService>, stream: &Stream) {
    let mut buf: Option<(Detached, Vec<u8>)> = None;
    loop {
        let Some(service) = service.upgrade() else {
            return;
        };
        let tuning = service.tuning();
        // A node whose own lease does not stand waits, keeping what it was
        // told, until it stands again.
        let standing = service.role.lease_standing();
        // The poller's reads nobody asks about any longer go, with no request.
        let idle = tuning.idle_max.saturating_mul(2);
        service
            .stream
            .polled
            .prune(crate::clock::now_millis(), idle);
        let wait = if standing {
            service.round(&tuning, &mut buf);
            service.wait_millis(&tuning)
        } else {
            LIVENESS_MILLIS
        };
        drop(service);
        let mut inner = stream.lock();
        let woken = std::mem::take(&mut inner.woken);
        if standing && (woken || inner.members || !inner.nudged.is_empty() || inner.reread) {
            continue;
        }
        let wait = Duration::from_millis(wait.clamp(1, LIVENESS_MILLIS));
        let _ = stream
            .wake
            .wait_timeout(inner, wait)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

impl ReplicationService {
    /// The worker's settings as the node's settings feed has them now.
    fn tuning(&self) -> Tuning {
        let snapshot = self.role.migration_nudges().settings();
        Tuning::of(snapshot.as_deref().map(|s| s as &dyn Source))
    }

    /// One round: the members and nudges first, then the registry reads
    /// due, then the polls due under the budget.
    fn round(self: &Arc<Self>, tuning: &Tuning, buf: &mut Option<(Detached, Vec<u8>)>) {
        // Copies held back while the lease did not stand start now.
        self.pump(tuning);
        let now = crate::clock::now_millis();
        let (members, nudged, all, due, retry) = {
            let mut inner = self.stream.lock();
            let retry = if inner.retry_at <= now {
                std::mem::take(&mut inner.retry)
            } else {
                BTreeSet::new()
            };
            let own_due = inner.own_at.is_some_and(|at| at <= now);
            if own_due {
                inner.own_at = None;
            }
            (
                std::mem::take(&mut inner.members) || own_due,
                std::mem::take(&mut inner.nudged),
                std::mem::take(&mut inner.reread),
                inner.registry_read_at.saturating_add(tuning.registry) <= now,
                retry,
            )
        };
        if members {
            self.own(tuning);
            self.members_moved();
        }
        for follower in nudged {
            self.consider_nudged(&follower, tuning);
        }
        for b in retry {
            self.read_bucket(b, tuning);
        }
        if all || due {
            self.reread(tuning, now, all);
        }
        self.first_copies(tuning, crate::clock::now_millis());
        self.polls(tuning, buf);
    }

    /// Runs the polls due now, earliest first, while the budget allows.
    fn polls(self: &Arc<Self>, tuning: &Tuning, buf: &mut Option<(Detached, Vec<u8>)>) {
        for _ in 0..POLLS_A_ROUND {
            let now = crate::clock::now_millis();
            let next = {
                let mut inner = self.stream.lock();
                if inner.table.next_due().is_none_or(|due| due > now)
                    || !inner.budget.may_poll(now, tuning.rate)
                {
                    return;
                }
                inner.table.pop_due(now).and_then(|(follower, shard)| {
                    let held = inner.table.get_mut(&follower)?;
                    let seen = held.shards.get(usize::try_from(shard).ok()?)?.seen;
                    Some((Arc::clone(&held.follow), held.copy.clone(), shard, seen))
                })
            };
            let Some((follow, copy, shard, seen)) = next else {
                continue;
            };
            // A copy built from older settings is built again: a remote's
            // settings may have changed.
            let current = self.role.migration_nudges().settings();
            let fresh = copy.filter(|(at, _)| current.as_ref().is_some_and(|c| Arc::ptr_eq(at, c)));
            let copy = match fresh {
                Some((_, copy)) => copy,
                None => match self.copy_of(&follow) {
                    Some(copy) => copy,
                    None => {
                        let outcome = step::Outcome::Passing(step::kind::REMOTE);
                        self.settle(&follow, shard, outcome, oss_meta::Seen::default(), tuning);
                        continue;
                    }
                },
            };
            let Some((_, buf)) = poll_buffer(&self.budget, buf) else {
                let outcome = step::Outcome::Passing(step::kind::MEMORY);
                self.settle(&follow, shard, outcome, seen, tuning);
                return;
            };
            let job = step::Job {
                follow,
                copy,
                shard,
                seen,
            };
            if job.follow.leader_bucket.is_some() {
                self.poll_bucket(&job, buf, tuning);
                continue;
            }
            let (outcome, seen, requests) = self.poll(&job, buf);
            self.stream.lock().budget.spend(requests, tuning.rate);
            self.settle(&job.follow, shard, outcome, seen, tuning);
        }
    }

    /// How long the worker may wait before its next round.
    fn wait_millis(&self, tuning: &Tuning) -> u64 {
        let now = crate::clock::now_millis();
        let mut inner = self.stream.lock();
        let mut at = now.saturating_add(LIVENESS_MILLIS);
        if let Some(due) = inner.table.next_due() {
            let due = if due <= now {
                inner.budget.ready_at(tuning.rate)
            } else {
                due
            };
            at = at.min(due);
        }
        if inner.served.values().any(|held| *held) {
            at = at.min(inner.registry_read_at.saturating_add(tuning.registry));
        }
        if !inner.retry.is_empty() {
            at = at.min(inner.retry_at);
        }
        if let Some(first) = inner.first_copies.values().map(|w| w.at).min() {
            at = at.min(first);
        }
        if let Some(own_at) = inner.own_at {
            at = at.min(own_at);
        }
        at.saturating_sub(now)
    }

    /// The copy of `follow`'s leader into it, its remote resolved from the
    /// node's settings feed and kept per remote; `None` while it cannot be.
    fn copy_of(&self, follow: &Arc<super::Follow>) -> Option<Arc<oss_meta::FollowCopy>> {
        let (snapshot, leader, base) = self.leader(&follow.leader_alias)?;
        let copy = Arc::new(
            oss_meta::FollowCopy::new(leader, &base, Arc::clone(&self.store), &self.base)
                .with_state(Arc::clone(&self.shards))
                .with_leader_bucket(follow.leader_bucket.as_deref()),
        );
        let mut inner = self.stream.lock();
        if let Some(held) = inner.table.get_mut(&follow.follower)
            && settle::same_follow(&held.follow, follow)
        {
            held.copy = Some((snapshot, Arc::clone(&copy)));
        }
        Some(copy)
    }

    /// Remote `alias`'s store and base, as the settings in force name it.
    fn leader(&self, alias: &str) -> Option<Leader> {
        let current = self.role.migration_nudges().settings()?;
        let mut leaders = self
            .stream
            .leaders
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((at, store, base)) = leaders.get(alias)
            && Arc::ptr_eq(at, &current)
        {
            return Some((Arc::clone(&current), Arc::clone(store), base.clone()));
        }
        let (store, base) = match self.remote_in(alias, &current) {
            Ok(remote) => remote,
            Err(_) => {
                oss_obs::warn!("replication remote not resolved", alias = alias);
                return None;
            }
        };
        let store: Arc<dyn BlobStore> = Arc::new(store);
        let leader = (current, store, base);
        leaders.insert(
            // ALLOC: one entry a remote, at most the remotes configured.
            alias.to_owned(),
            leader.clone(),
        );
        Some(leader)
    }
}

/// The poll thread's register buffer, reserved once from the node's
/// request-body pool.
fn poll_buffer<'b>(
    budget: &oss_mem::MemoryBudget,
    buf: &'b mut Option<(Detached, Vec<u8>)>,
) -> Option<&'b mut (Detached, Vec<u8>)> {
    if buf.is_none() {
        let mut scratch = Detached::new(budget.clone());
        scratch.reserve(step::MANIFEST_BYTES).ok()?;
        // ALLOC: one register buffer a node's worker, reserved above.
        *buf = Some((scratch, vec![0u8; step::MANIFEST_BYTES]));
    }
    buf.as_mut()
}
