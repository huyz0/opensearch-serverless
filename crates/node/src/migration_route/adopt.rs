//! Taking over a migration whose node is gone (docs/specs/index-migration
//! AC-13).
//!
//! Each registry bucket has one owner: the live member that ranks first
//! for `migration-bucket-<b>`. When the live members change so that a
//! process is gone, and once when this node first learns them, every node
//! reads the buckets it owns, and for each active run whose node is not
//! live it reads the run's record and ends it the way the record says:
//!
//! - a record that is final is marked final in its bucket;
//! - a record a cancel was asked of is written `cancelled`;
//! - a run that never named its seal generation copied nothing, and is
//!   written `failed`;
//! - any other run is resumed on the node that writes source shard 0, which
//!   claims it by the record's compare-and-swap and moves the target's seal
//!   on, exactly as `_resume` does; a resume it refuses for good (the source
//!   deleted, a shard written elsewhere, a run that reached its cutover) is
//!   written `failed` with why, so it can be resumed by hand.
//!
//! An entry with no record after [`ORPHAN_GRACE_MILLIS`] is a start that
//! stopped between its entry and its record, and is removed.
//!
//! Nothing is read on a timer: a pass runs on a change of the live
//! processes only, and again, backing off, only while one could not finish.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use oss_format::NodeLease;
use oss_writer::bulk::Owner;

use super::MigrationService;
use crate::writer::migrate::bucket::{self, Entry};
use crate::writer::migrate::record::{self, Phase, Record};

#[path = "adopt_soon.rs"]
mod soon;
#[path = "adopt_take.rs"]
mod take;

pub(super) use soon::{Soon, retry_at};

/// How long a registry entry may name no record before it is taken for a
/// start that stopped between the two writes.
pub(super) const ORPHAN_GRACE_MILLIS: u64 = 10 * 60 * 1000;

/// The first wait before a pass that could not finish runs again; it
/// doubles to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);

/// How often the adopter thread checks that its service is still there,
/// reading nothing.
const LIVENESS: Duration = Duration::from_secs(5);

/// The most runs a pass keeps to judge again; past it the next try reads
/// every owned bucket again.
const MAX_AGAIN: usize = 4096;

/// The wait between tries to resume a due failed run that no node took;
/// it grows by itself each try.
const RESUME_FIRST_MILLIS: u64 = 30_000;

/// The tries a run whose node is gone gets before it is written `failed`
/// with the last reason: with the backoff, about 20 minutes.
const MAX_TRIES: u32 = 8;

/// A run left by a pass, to judge again.
#[derive(Debug)]
pub(super) struct Again {
    entry: Entry,
    tries: u32,
    why: String,
}

/// What is left after a pass.
#[derive(Debug, Default)]
pub(super) enum Left {
    /// Nothing.
    #[default]
    Nothing,
    /// These runs, of a registry of this many buckets, to judge again,
    /// each with its tries so far and why the last was left.
    Runs(u32, Vec<Again>),
    /// The owned buckets, to read again.
    Buckets,
}

/// The (node, ephemeral id) pairs of `members`.
fn processes(members: &[NodeLease]) -> impl Iterator<Item = (&str, &str)> {
    members
        .iter()
        .map(|l| (l.node_id.as_str(), l.ephemeral_id.as_str()))
}

/// Whether `members` holds the process `(node, ephemeral)`.
pub(super) fn is_live(members: &[NodeLease], node: &str, ephemeral: &str) -> bool {
    processes(members).any(|p| p == (node, ephemeral))
}

/// How young a run may be and still be one a stale view of the members
/// does not know yet: two lease lifetimes, the longest any member says.
fn youth_millis(members: &[NodeLease]) -> u64 {
    let lifetime = members
        .iter()
        .filter_map(|l| l.lifetime_millis)
        .max()
        .unwrap_or(60_000);
    u64::try_from(lifetime).unwrap_or(60_000).saturating_mul(2)
}

/// Whether a process of `was` is not in `now`.
fn departed(was: &[NodeLease], now: &[NodeLease]) -> bool {
    processes(was).any(|p| !processes(now).any(|q| q == p))
}

/// Starts the adopter for `service`: told by its live members, it runs a
/// pass on its own thread, so the lease thread is never held.
pub(super) fn watch(service: &Arc<MigrationService>) {
    let (tell, told) = std::sync::mpsc::sync_channel::<()>(1);
    let _ = service.soon.tell.set(tell);
    if let Some(fleet) = service.fleet.clone() {
        let soon = Arc::clone(&service.soon);
        fleet.watch(Box::new(move |was, now| {
            if !now.is_empty() && (was.is_empty() || departed(was, now)) {
                soon.members_changed();
            }
        }));
        // Members already known when the adopter starts are its first view.
        if !fleet.get().is_empty() {
            service.soon.members_changed();
        }
    }
    let weak = Arc::downgrade(service);
    let spawned = std::thread::Builder::new()
        .name("oss-migration-adopt".to_owned())
        .spawn(move || adopter(&weak, &told));
    if let Err(e) = spawned {
        oss_obs::warn!(
            "migration adopter not started",
            reason = e.to_string().as_str()
        );
    }
}

/// Runs a pass each time the members change, and again, backing off,
/// while one left something; a pass again after a wait judges only the
/// runs left. Resumes each queued failed run once due. Ends once its
/// service is gone.
fn adopter(service: &Weak<MigrationService>, told: &Receiver<()>) {
    let mut retry: Option<(Instant, Duration)> = None;
    let mut left = Left::Nothing;
    loop {
        let now = Instant::now();
        let (soon, queue) = service.upgrade().map_or((None, None), |s| {
            let at = crate::writer::now_millis();
            (s.soon.next(at), s.queue.next(at))
        });
        let wait = [
            Some(LIVENESS),
            retry.map(|(at, _)| at.saturating_duration_since(now)),
            soon,
            queue,
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(LIVENESS);
        match told.recv_timeout(wait) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let Some(service) = service.upgrade() else {
            return;
        };
        let members = service.soon.members.swap(false, Ordering::AcqRel);
        service.drain();
        for (id, tries) in service.soon.take_due(crate::writer::now_millis()) {
            service.resume_due(&id, tries);
        }
        let again_due = retry.is_some_and(|(at, _)| Instant::now() >= at);
        if !members && !again_due {
            continue;
        }
        left = match (members, std::mem::take(&mut left)) {
            (false, Left::Runs(count, runs)) => service.adopt_again(count, runs),
            _ => service.adopt_pass(),
        };
        retry = match left {
            Left::Nothing => None,
            _ => {
                let wait = retry.map_or(RETRY_FIRST, |(_, w)| w.saturating_mul(2).min(RETRY_MAX));
                Some((
                    Instant::now()
                        .checked_add(wait)
                        .unwrap_or_else(Instant::now),
                    wait,
                ))
            }
        };
    }
}

impl MigrationService {
    /// Reads the buckets this node owns and ends or resumes each run whose
    /// node is gone: what is left to try again.
    pub(super) fn adopt_pass(&self) -> Left {
        let Some(fleet) = &self.fleet else {
            return Left::Nothing;
        };
        let live = fleet.get();
        if live.is_empty() {
            return Left::Nothing;
        }
        if !self.role.lease_standing() {
            return Left::Buckets;
        }
        let count = match self.buckets.get() {
            Some(count) => *count,
            None => match bucket::count_if_set(&*self.store, &bucket::migrations(&self.base)) {
                // No run was ever registered: nothing to take over.
                Ok(None) => return Left::Nothing,
                Ok(Some(count)) => *self.buckets.get_or_init(|| count),
                Err(e) => {
                    oss_obs::warn!("migration buckets not read", reason = e.as_str());
                    return Left::Buckets;
                }
            },
        };
        let mut again = Vec::new();
        for b in 0..count {
            // ALLOC: one name a bucket a pass, bounded by the count.
            let role = format!("migration-bucket-{b}");
            if !oss_cluster::placement::reapers_for(&role, live.iter(), 1)
                .contains(&self.node.as_str())
            {
                continue;
            }
            if !self.adopt_bucket(count, b, &live, &mut again) || again.len() > MAX_AGAIN {
                return Left::Buckets;
            }
        }
        if again.is_empty() {
            Left::Nothing
        } else {
            Left::Runs(count, again)
        }
    }

    /// Judges `runs` again, as a pass did: what is left. A run left
    /// [`MAX_TRIES`] times is written `failed` with why.
    pub(super) fn adopt_again(&self, count: u32, runs: Vec<Again>) -> Left {
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        if live.is_empty() || !self.role.lease_standing() {
            return Left::Buckets;
        }
        // ALLOC: one entry a run left, bounded by MAX_AGAIN.
        let mut again = Vec::new();
        for mut run in runs {
            let Err(why) = self.adopt_entry(count, &run.entry, &live) else {
                continue;
            };
            run.tries = run.tries.saturating_add(1);
            run.why = why;
            if run.tries < MAX_TRIES {
                again.push(run);
                continue;
            }
            // ALLOC: error path; one message.
            let why = format!(
                "its node is gone and it was not resumed in {MAX_TRIES} tries: {}",
                run.why
            );
            if let Ok(Some((record, _))) = record::read(&*self.store, &self.base, &run.entry.id) {
                self.end_if_gone(&record, &live, (Phase::Failed, &why));
            }
        }
        if again.is_empty() {
            Left::Nothing
        } else {
            Left::Runs(count, again)
        }
    }

    /// Ends or resumes each run of bucket `b` whose node is not in `live`,
    /// keeping in `again` those not judged: whether the bucket was read.
    fn adopt_bucket(&self, count: u32, b: u32, live: &[NodeLease], again: &mut Vec<Again>) -> bool {
        let active = match bucket::scan(
            &*self.store,
            &crate::writer::migrate::bucket::migrations(&self.base),
            b,
        ) {
            Ok(active) => active,
            Err(e) => {
                oss_obs::warn!("migration bucket not read", bucket = b, reason = e.as_str());
                return false;
            }
        };
        for entry in active {
            if let Err(why) = self.adopt_entry(count, &entry, live) {
                // ALLOC: one entry a run left, bounded by MAX_AGAIN.
                again.push(Again {
                    entry,
                    tries: 1,
                    why,
                });
            }
        }
        true
    }

    /// Ends or resumes the run of `entry` if its node is not in `live`: an
    /// error, why, when it is left to judge again.
    fn adopt_entry(&self, count: u32, entry: &Entry, live: &[NodeLease]) -> Result<(), String> {
        let here = |node: &str, ephemeral: &str| node == self.node && ephemeral == self.ephemeral;
        // A live process's run is its own, read nothing more. One that names
        // this process but no longer runs here ended without its end.
        if let Some((node, ephemeral)) = &entry.runner
            && is_live(live, node, ephemeral)
            && !(here(node, ephemeral)
                && !self.running().contains_key(&entry.id)
                && !self.soon.holds(&entry.id)
                && !self.queue.holds(&entry.id))
        {
            return Ok(());
        }
        let (record, at) = match record::read(&*self.store, &self.base, &entry.id) {
            Ok(Some(read)) => read,
            Ok(None) => return self.orphan(count, entry),
            Err(e) => return Err(e),
        };
        let buckets = (self.base.as_str(), count);
        let entry_says = super::ended::entry_of(&record);
        if entry_says.started_millis != entry.started_millis || entry_says.runner != entry.runner {
            // A start or resume that lost the record to another left the
            // entry naming it: the entry is made the record's again.
            bucket::put(
                &*self.store,
                &crate::writer::migrate::bucket::migrations(&self.base),
                count,
                &entry_says,
            )?;
        }
        if let Some(at) = record.retry_at_millis
            && record.phase == Phase::Failed
        {
            // A failed run to resume on its own: its node does, while live;
            // once it is gone, this owner does.
            if let (Some(node), Some(ephemeral)) = (&record.node, &record.ephemeral)
                && is_live(live, node, ephemeral)
                && !here(node, ephemeral)
            {
                return Ok(());
            }
            self.soon.add(at, &record.id);
            return Ok(());
        }
        if record.phase.is_final() {
            super::ended::mark_final(&*self.store, buckets, &record);
            return Ok(());
        }
        if let (Some(node), Some(ephemeral)) = (&record.node, &record.ephemeral) {
            let ours = here(node, ephemeral);
            if (is_live(live, node, ephemeral) && !ours)
                || (ours
                    && (self.running().contains_key(&record.id) || self.queue.holds(&record.id)))
            {
                return Ok(());
            }
        }
        // A run younger than a stale view's lag may be one this node does not
        // see as live yet: judged once it is older.
        let age = crate::writer::now_millis().saturating_sub(record.started_millis);
        if age < youth_millis(live) {
            return Err("started too lately to tell whether its node is gone".to_owned());
        }
        if record.cancel_requested {
            let why = "cancelled while its node was gone";
            super::ended::end(&*self.store, buckets, record, at, (Phase::Cancelled, why));
            return Ok(());
        }
        if record.seal.is_none() && record.queued && record.phase == Phase::Copying {
            // Queued, so it copied nothing and moved no seal: it waits again
            // on its source's writer.
            return self.dispatch(&record);
        }
        if record.seal.is_none() {
            let why = "its node stopped before it copied anything: start a new migration instead";
            super::ended::end(&*self.store, buckets, record, at, (Phase::Failed, why));
            return Ok(());
        }
        self.dispatch(&record)
    }

    /// Removes `entry`, which names no record, once its grace has passed.
    fn orphan(&self, count: u32, entry: &Entry) -> Result<(), String> {
        let age = crate::writer::now_millis().saturating_sub(entry.started_millis);
        if age < ORPHAN_GRACE_MILLIS {
            return Ok(());
        }
        // Fenced by its start, so a start under the id since keeps its own.
        bucket::remove(
            &*self.store,
            &crate::writer::migrate::bucket::migrations(&self.base),
            count,
            &entry.id,
            entry.started_millis,
        )
    }

    /// Resumes failed run `id`, queued here and now due, on the node that
    /// writes its source's shard 0; queued again, backing off, while that
    /// does not settle it, and written `failed` after [`MAX_TRIES`].
    fn resume_due(&self, id: &str, tries: u32) {
        let record = match record::read(&*self.store, &self.base, id) {
            Ok(Some((record, _))) => record,
            Ok(None) => return,
            Err(why) => return self.resume_later(id, tries, &why),
        };
        if !take::waits(&record) {
            return;
        }
        let why = match self.dispatch(&record) {
            // Settled unless the record still waits: a node of an older
            // build, or one that judged it otherwise, may leave it so.
            Ok(()) => match record::read(&*self.store, &self.base, id) {
                Ok(Some((fresh, _))) if take::waits(&fresh) => {
                    "it still waits after it was asked to resume".to_owned()
                }
                Ok(_) => return,
                Err(why) => why,
            },
            Err(why) => why,
        };
        let tries = tries.saturating_add(1);
        if tries < MAX_TRIES {
            let wait = RESUME_FIRST_MILLIS.saturating_mul(u64::from(tries));
            self.soon
                .add_try(crate::writer::now_millis().saturating_add(wait), id, tries);
            return;
        }
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        // ALLOC: error path; one message.
        let why = format!("it could not be resumed in {MAX_TRIES} tries: {why}");
        self.end_if_gone(&record, &live, (Phase::Failed, &why));
    }

    /// Queues `id` again after a try to resume it that settled nothing.
    fn resume_later(&self, id: &str, tries: u32, why: &str) {
        oss_obs::warn!(
            "migration waiting to be resumed not read",
            id = id,
            reason = why
        );
        let tries = tries.saturating_add(1);
        if tries >= MAX_TRIES {
            // Left waiting: the next pass that judges it queues it again.
            return;
        }
        let wait = RESUME_FIRST_MILLIS.saturating_mul(u64::from(tries));
        self.soon
            .add_try(crate::writer::now_millis().saturating_add(wait), id, tries);
    }

    /// Resumes `record`'s run on the node that writes its source's shard 0:
    /// an error, why, when that node did not settle it.
    fn dispatch(&self, record: &Record) -> Result<(), String> {
        let owner = self
            .role
            .index_info(&record.source)
            .map_or(Owner::Local, |info| self.role.owner(&info, 0));
        let asked = match &owner {
            Owner::Local => self.adopt(&record.id),
            Owner::Node(node) => self.role.migration_adopt_remote(node, &record.id),
        };
        asked.map(|_| ()).inspect_err(|e| {
            oss_obs::warn!(
                "migration whose node is gone not resumed yet",
                id = record.id.as_str(),
                reason = e.as_str()
            );
        })
    }
}

#[cfg(test)]
mod tests {
    use super::departed;
    use oss_format::NodeLease;

    fn lease(node: &str, ephemeral: &str) -> NodeLease {
        NodeLease::new(node, ephemeral, "127.0.0.1:9300", 0)
    }

    #[test]
    fn a_process_gone_is_a_departure_and_a_join_is_not() {
        let a = [lease("a", "1")];
        let ab = [lease("a", "1"), lease("b", "1")];
        let a2 = [lease("a", "2")];
        assert!(!departed(&a, &ab), "a join");
        assert!(departed(&ab, &a), "b left");
        assert!(departed(&a, &a2), "a restarted");
        assert!(!departed(&[], &a), "first view");
    }
}
