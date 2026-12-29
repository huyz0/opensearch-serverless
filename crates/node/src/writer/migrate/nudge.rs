//! The word that a migration's record changed under its run: a cancel or a
//! signal written from another node. The node that took it tells the node
//! the record names (`internal:serverless/migrate/nudge`), whose run reads
//! its record at its next check rather than at its next checkpoint, so a
//! waiting run reads nothing on a timer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_transport::actions::migrate::{NudgeRequest, NudgeResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::super::WriterRole;

/// The migrations running on this node, each with the flag a nudge sets.
#[derive(Default)]
pub struct Nudges(Mutex<HashMap<String, Arc<AtomicBool>>>);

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
        let mut map = self.nudges.0.lock().unwrap_or_else(PoisonError::into_inner);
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
        self.0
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
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(id).is_some_and(|flag| {
            flag.store(true, Ordering::Release);
            true
        })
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
        let running = self.role.migration_nudges().nudge(&ask.id);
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
}
