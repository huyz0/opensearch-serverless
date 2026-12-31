//! The word that a migration's record changed under its run: a cancel or a
//! signal written from another node. The node that took it tells the node
//! the record names (`internal:serverless/migrate/nudge`), whose run reads
//! its record at its next check rather than at its next checkpoint, so a
//! waiting run reads nothing on a timer.
//!
//! The same ask, as `internal:serverless/migrate/adopt`, asks the node that
//! writes a migration's source to resume a run whose node is gone: the
//! migration routes answer it through the hook they set here.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use oss_transport::actions::leader_poll::{LeaderPollRequest, LeaderPollResponse};
use oss_transport::actions::migrate::{NudgeRequest, NudgeResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::super::WriterRole;

/// Resumes a migration whose node is gone, here: whether its run now runs
/// here.
pub type Adopt = Box<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

/// What drops a queued migration a nudge names, once its record ended.
pub type Unqueue = Box<dyn Fn(&str) + Send + Sync>;

/// Answers another node's ask for a leader bucket's moved members.
pub type LeaderPoll = Box<dyn Fn(&LeaderPollRequest) -> LeaderPollResponse + Send + Sync>;

/// The migrations running on this node, each with the flag a nudge sets,
/// and what resumes one whose node is gone.
#[derive(Default)]
pub struct Nudges {
    seats: Mutex<HashMap<String, Arc<AtomicBool>>>,
    adopt: OnceLock<Adopt>,
    unqueue: OnceLock<Unqueue>,
    /// What holds or drops a follow a nudge names, on the node serving its
    /// registry bucket.
    follow: OnceLock<Unqueue>,
    /// The leader poller on this node, once its replication service runs.
    leader_poll: OnceLock<LeaderPoll>,
    /// The cluster settings in force, which the node's settings poll
    /// replaces: the follow worker reads its settings here, with no request.
    settings: OnceLock<Arc<oss_types::settings::Live>>,
    /// Reads of a leader bucket this node's follows made themselves after
    /// asking its poller while it was reading the bucket itself.
    leader_busy: AtomicU64,
    /// Reads of a leader bucket this node's follows made themselves after
    /// asking its poller for any other reason: unreached, refused, behind.
    leader_fallbacks: AtomicU64,
}

/// A run's place in [`Nudges`], left when dropped.
pub struct Seat<'a> {
    nudges: &'a Nudges,
    id: String,
    flag: Arc<AtomicBool>,
}

impl Seat<'_> {
    /// Whether the run was nudged since it last asked, clearing the flag.
    #[must_use]
    pub fn take(&self) -> bool {
        self.flag.swap(false, Ordering::AcqRel)
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        let mut map = self
            .nudges
            .seats
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.id)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flag))
        {
            map.remove(&self.id);
        }
    }
}

impl Nudges {
    /// Seats the run of migration `id` here.
    pub fn enter(&self, id: &str) -> Seat<'_> {
        let flag = Arc::new(AtomicBool::new(false));
        // ALLOC: one entry a migration running here, bounded by max_running.
        self.seats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), Arc::clone(&flag));
        Seat {
            nudges: self,
            id: id.to_owned(),
            flag,
        }
    }

    /// Nudges the run of migration `id`: whether it runs here.
    pub fn nudge(&self, id: &str) -> bool {
        let map = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(id).is_some_and(|flag| {
            flag.store(true, Ordering::Release);
            true
        })
    }

    /// Sets what resumes a migration whose node is gone; the first set
    /// stays.
    pub fn set_adopt(&self, adopt: Adopt) {
        let _ = self.adopt.set(adopt);
    }

    /// Sets what drops a queued migration a nudge names; the first set
    /// stays.
    pub fn set_unqueue(&self, unqueue: Unqueue) {
        let _ = self.unqueue.set(unqueue);
    }

    /// Sets what holds or drops a follow a nudge names; the first set stays.
    pub fn set_follow(&self, follow: Unqueue) {
        let _ = self.follow.set(follow);
    }

    /// Sets the leader poller; the first set stays.
    pub fn set_leader_poll(&self, poll: LeaderPoll) {
        let _ = self.leader_poll.set(poll);
    }

    /// The answer of this node's leader poller to `ask`; with none running
    /// here, the word to read the bucket itself.
    pub fn leader_poll(&self, ask: &LeaderPollRequest) -> LeaderPollResponse {
        match self.leader_poll.get() {
            Some(poll) => poll(ask),
            None => LeaderPollResponse::ReadYourself(
                // ALLOC: one reason an answer.
                "replication is not running on the poller".to_owned(),
            ),
        }
    }

    /// Notes a read of a leader bucket this node made itself after asking
    /// its poller, which was `busy` reading it or answered no for another
    /// reason.
    pub(crate) fn note_leader_fallback(&self, busy: bool) {
        let count = if busy {
            &self.leader_busy
        } else {
            &self.leader_fallbacks
        };
        count.fetch_add(1, Ordering::Relaxed);
    }

    /// The reads of a leader bucket this node made itself after asking its
    /// poller, so far: those while the poller was reading it, and the rest.
    pub fn leader_fallbacks(&self) -> (u64, u64) {
        (
            self.leader_busy.load(Ordering::Relaxed),
            self.leader_fallbacks.load(Ordering::Relaxed),
        )
    }

    /// Sets the cluster settings in force; the first set stays.
    pub fn set_settings(&self, live: Arc<oss_types::settings::Live>) {
        let _ = self.settings.set(live);
    }

    /// The cluster settings in force, once the node's poll of them runs.
    pub fn settings(&self) -> Option<Arc<oss_types::settings::Snapshot>> {
        self.settings.get().map(|live| live.current())
    }

    /// Tells the follow worker here that follow `follower` started or
    /// stopped: whether one runs here to be told.
    pub fn follow_nudged(&self, follower: &str) -> bool {
        self.follow.get().is_some_and(|follow| {
            follow(follower);
            true
        })
    }

    /// Nudges the run of migration `id`, or a start of it queued here:
    /// whether it runs here.
    pub fn nudge_or_unqueue(&self, id: &str) -> bool {
        let running = self.nudge(id);
        if !running && let Some(unqueue) = self.unqueue.get() {
            unqueue(id);
        }
        running
    }

    /// Resumes migration `id` here: whether its run now runs here.
    ///
    /// # Errors
    ///
    /// Nothing set to resume it, or the resume failing.
    pub fn adopt(&self, id: &str) -> Result<bool, String> {
        let adopt = self
            .adopt
            .get()
            .ok_or("this node does not run migrations")?;
        adopt(id)
    }
}

impl WriterRole {
    /// The migrations running here, for their runs and their nudges.
    #[must_use]
    pub fn migration_nudges(&self) -> &Nudges {
        &self.splits.nudges
    }

    /// Tells node `node` that migration `id`'s record changed: whether its
    /// run is there.
    ///
    /// # Errors
    ///
    /// The node not reached.
    pub fn migration_nudge_remote(&self, node: &str, id: &str) -> Result<bool, String> {
        self.routes.nudge_remote(node, id)
    }

    /// Tells node `node`, serving follow `follower`'s registry bucket, that
    /// the follow started or stopped: whether a worker there was told.
    ///
    /// # Errors
    ///
    /// The node not reached.
    pub fn follow_nudge_remote(&self, node: &str, follower: &str) -> Result<bool, String> {
        self.routes.follow_nudge_remote(node, follower)
    }

    /// Asks node `node`, a leader bucket's poller, for the members that
    /// moved.
    ///
    /// # Errors
    ///
    /// The node not reached.
    pub fn leader_poll_remote(
        &self,
        node: &str,
        ask: &LeaderPollRequest,
    ) -> Result<LeaderPollResponse, String> {
        self.routes.leader_poll_remote(node, ask)
    }

    /// Asks node `node` to resume migration `id`, whose node is gone:
    /// whether its run now runs there.
    ///
    /// # Errors
    ///
    /// The node not reached, or the resume failing there.
    pub fn migration_adopt_remote(&self, node: &str, id: &str) -> Result<bool, String> {
        self.routes.adopt_remote(node, id)
    }

    /// Opens here every shard of `index` not open here, as a run taking
    /// over from a node that is gone needs them: a shard whose head the
    /// gone node's claim still holds is refused until the claim lapses.
    ///
    /// # Errors
    ///
    /// A shard that could not be opened here: why, and the live node whose
    /// head holds it when that is why.
    pub fn migration_open_source(
        &self,
        index: &oss_writer::bulk::IndexInfo,
    ) -> Result<(), (String, Option<String>)> {
        for shard in 0..index.shards {
            self.slot_or_open(index, shard)
                .map_err(|e| (e.reason, e.holder))?;
        }
        Ok(())
    }
}

/// Answers [`oss_transport::actions::migrate::NUDGE_ACTION`] for the runs
/// of `role`.
pub struct NudgeHandler {
    role: Arc<WriterRole>,
}

impl NudgeHandler {
    /// A handler nudging the runs on `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for NudgeHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = NudgeRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad nudge: {e}"), "BAD_REQUEST")
        })?;
        let running = self.role.migration_nudges().nudge_or_unqueue(&ask.id);
        NudgeResponse { running }.write(out).map_err(|_| {
            RemoteException::status("the answer could not be written", "INTERNAL_SERVER_ERROR")
        })
    }
}

/// Answers [`oss_transport::actions::migrate::FOLLOW_NUDGE_ACTION`]: tells
/// the follow worker of `role`'s node.
pub struct FollowNudgeHandler {
    role: Arc<WriterRole>,
}

impl FollowNudgeHandler {
    /// A handler telling the follow worker on `role`'s node.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for FollowNudgeHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = NudgeRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad follow nudge: {e}"), "BAD_REQUEST")
        })?;
        let running = self.role.migration_nudges().follow_nudged(&ask.id);
        NudgeResponse { running }.write(out).map_err(|_| {
            RemoteException::status("the answer could not be written", "INTERNAL_SERVER_ERROR")
        })
    }
}

/// Answers [`oss_transport::actions::leader_poll::LEADER_POLL_ACTION`]:
/// the leader poller here answers.
pub struct LeaderPollHandler {
    role: Arc<WriterRole>,
}

impl LeaderPollHandler {
    /// A handler asking the leader poller on `role`'s node.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for LeaderPollHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = LeaderPollRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad leader poll: {e}"), "BAD_REQUEST")
        })?;
        let answer = self.role.migration_nudges().leader_poll(&ask);
        answer.write(out).map_err(|_| {
            RemoteException::status("the answer could not be written", "INTERNAL_SERVER_ERROR")
        })
    }
}

/// Answers [`oss_transport::actions::migrate::ADOPT_ACTION`]: resumes the
/// migration here.
pub struct AdoptHandler {
    role: Arc<WriterRole>,
}

impl AdoptHandler {
    /// A handler resuming migrations on `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for AdoptHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = NudgeRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad adopt: {e}"), "BAD_REQUEST")
        })?;
        let running = self
            .role
            .migration_nudges()
            .adopt(&ask.id)
            .map_err(|e| RemoteException::status(&e, "SERVICE_UNAVAILABLE"))?;
        NudgeResponse { running }.write(out).map_err(|_| {
            RemoteException::status("the answer could not be written", "INTERNAL_SERVER_ERROR")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Nudges;

    #[test]
    fn a_nudge_reaches_a_seated_run_once_and_nothing_after_it_left() {
        let nudges = Nudges::default();
        assert!(!nudges.nudge("m"), "nothing runs");
        {
            let seat = nudges.enter("m");
            assert!(!seat.take());
            assert!(nudges.nudge("m"));
            assert!(seat.take(), "nudged");
            assert!(!seat.take(), "once");
        }
        assert!(!nudges.nudge("m"), "the run left");
    }

    #[test]
    fn a_node_counts_its_own_reads_of_a_leader_bucket_by_why() {
        let nudges = Nudges::default();
        nudges.note_leader_fallback(true);
        nudges.note_leader_fallback(false);
        nudges.note_leader_fallback(false);
        assert_eq!(nudges.leader_fallbacks(), (1, 2));
    }
}
