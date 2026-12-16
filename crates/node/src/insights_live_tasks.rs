//! The running searches as tasks (`docs/specs/search-tasks`): the table
//! answers what the task registry asks, and sweeps for searches whose client
//! went.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Entry, LiveTable};
pub use crate::search_task::{MSEARCH_ACTION, SEARCH_ACTION, SearchTask, SearchTasks};

/// The most bytes of a search's body a task description keeps.
const DESCRIPTION_BODY: usize = 512;

impl LiveTable {
    fn number(&self, id: u64) -> u64 {
        self.origin.saturating_add(id)
    }

    fn id_of(&self, number: u64) -> Option<u64> {
        number.checked_sub(self.origin)
    }

    fn task(&self, id: u64, e: &Entry, now: Instant) -> SearchTask {
        // ALLOC: one description and one opaque id a listed search.
        let mut description = format!("indices[{}], source[", e.indices);
        let mut end = e.body.len().min(DESCRIPTION_BODY);
        while !e.body.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        description.push_str(e.body.get(..end).unwrap_or_default());
        description.push(']');
        SearchTask {
            number: self.number(id),
            action: if e.msearch {
                MSEARCH_ACTION
            } else {
                SEARCH_ACTION
            },
            start_millis: e.at_millis,
            running_nanos: super::nanos(now.saturating_duration_since(e.started)),
            description,
            opaque_id: e.opaque_id.clone(),
            cancelled_at: e.cancelled_at,
        }
    }

    /// Cancels the searches whose client closed its connection, among those
    /// that have run for `older_than`; returns how many it cancelled. A peek
    /// is a system call, so a search shorter than the interval costs none.
    pub fn sweep(&self, older_than: Duration) -> usize {
        let now = Instant::now();
        let due: Vec<_> = {
            let entries = self.lock();
            entries
                .iter()
                .filter(|(_, e)| {
                    !e.disconnected && now.saturating_duration_since(e.started) >= older_than
                })
                .filter_map(|(id, e)| Some((*id, e.peer.clone()?, e.control.clone()?)))
                .collect() // ALLOC: two handles a search older than the interval, bounded by the table.
        };
        let mut gone: usize = 0;
        for (id, peer, control) in due {
            if !peer.gone() {
                continue;
            }
            let mut entries = self.lock();
            // It may have ended while its client was looked at.
            let Some(e) = entries.get_mut(&id) else {
                continue;
            };
            control.cancel();
            e.disconnected = true;
            e.cancelled_at.get_or_insert_with(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
            });
            drop(entries);
            self.disconnected.fetch_add(1, Ordering::Relaxed);
            gone = gone.saturating_add(1);
        }
        gone
    }
}

fn sees(owner: Option<&String>, viewer: Option<&str>) -> bool {
    owner.is_none_or(|o| viewer == Some(o.as_str()))
}

impl SearchTasks for LiveTable {
    fn running(&self, viewer: Option<&str>) -> Vec<SearchTask> {
        let now = Instant::now();
        self.lock()
            .iter()
            .filter(|(_, e)| e.control.is_some() && sees(e.owner.as_ref(), viewer))
            .map(|(id, e)| self.task(*id, e, now))
            .collect() // ALLOC: one record a running search, bounded by the table.
    }

    fn find(&self, number: u64, viewer: Option<&str>) -> Option<SearchTask> {
        let id = self.id_of(number)?;
        let entries = self.lock();
        let e = entries.get(&id)?;
        (e.control.is_some() && sees(e.owner.as_ref(), viewer))
            .then(|| self.task(id, e, Instant::now()))
    }

    fn cancel(&self, numbers: &[u64], viewer: Option<&str>, now: u64) {
        let mut entries = self.lock();
        for id in numbers.iter().filter_map(|n| self.id_of(*n)) {
            let Some(e) = entries.get_mut(&id) else {
                continue;
            };
            if viewer.is_none() || !sees(e.owner.as_ref(), viewer) {
                continue;
            }
            if let Some(control) = &e.control {
                e.cancelled_at.get_or_insert(now);
                control.cancel();
            }
        }
    }

    fn any_running(&self, numbers: &[u64]) -> bool {
        let entries = self.lock();
        numbers
            .iter()
            .filter_map(|n| self.id_of(*n))
            .any(|id| entries.contains_key(&id))
    }
}
