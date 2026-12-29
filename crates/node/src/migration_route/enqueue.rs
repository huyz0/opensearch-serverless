//! Reserving a slot for a start, or a place in its node's queue past the
//! running limit, and recording a queued start (docs/specs/index-migration
//! AC-15, ADR 0220 item 16).

use std::sync::Arc;

use oss_rest::RestError;

use super::launch::{Launched, Prior};
use super::queue::{Full, Item};
use super::runner::Control;
use super::start::{self, Start};
use super::{MigrationService, exists, refuse, unavailable};
use crate::writer::migrate::bucket;
use crate::writer::migrate::record;
use crate::writer::migrate::settings::{MAX_QUEUED, MAX_QUEUED_PER_TENANT, MAX_RUNNING};

impl MigrationService {
    /// Reserves a slot for `control`'s run as migration `id`, or tells it
    /// to queue: whether it queues. A start overlapping a run or a queued
    /// start is refused; past the running limit, a start that may queue
    /// queues, any other is refused.
    pub(super) fn reserve(
        &self,
        id: &str,
        control: &Arc<Control>,
        prior: &Prior,
        values: &dyn oss_types::settings::Source,
    ) -> Result<bool, RestError> {
        let max = MAX_RUNNING.get(values).unwrap_or(MAX_RUNNING.default());
        // Reserved before the record is written, so two starts racing on
        // one index (as source or target) cannot both run.
        let mut running = self.running();
        let other = running
            .iter()
            .find(|(_, c)| c.overlaps(control))
            .map(|(other, _)| other.clone())
            .or_else(|| self.queue.overlapping(control));
        if let Some(other) = other {
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!("migration [{other}] already reads or writes one of these indices"),
            ));
        }
        let full = i64::try_from(running.len()).unwrap_or(i64::MAX) >= max;
        let bounds = queue_bounds(values);
        // A new start queues behind ready starts waiting, so it never takes
        // a slot that freed for them before the queue's drain runs.
        let behind = matches!(prior, Prior::New)
            && bounds.0 > 0
            && (full
                || self
                    .queue
                    .has_pickable(&running, crate::writer::now_millis()));
        if behind {
            let item = Item::new(id, &control.tenant, 0, Arc::clone(control));
            return match self.queue.push(item, bounds) {
                Ok(()) => Ok(true),
                // A start of the same id racing this one won its place.
                Err((Full::Held, _)) => Err(exists(id)),
                Err((bound, why)) => {
                    let key = match bound {
                        Full::Tenant => MAX_QUEUED_PER_TENANT.key(),
                        Full::Node | Full::Held => MAX_QUEUED.key(),
                    };
                    Err(refuse(
                        429,
                        "rejected_execution_exception",
                        // ALLOC: error path; one message.
                        format!(
                            "{max} migrations already run on this node ({}) and {why} ({key})",
                            MAX_RUNNING.key()
                        ),
                    ))
                }
            };
        }
        if full {
            return Err(refuse(
                429,
                "rejected_execution_exception",
                // ALLOC: error path; one message.
                format!(
                    "{max} migrations already run on this node ({})",
                    MAX_RUNNING.key()
                ),
            ));
        }
        running.insert(id.to_owned(), Arc::clone(control));
        Ok(false)
    }

    /// Refuses a target that holds documents.
    pub(super) fn empty_target(&self, checked: &Start) -> Result<(), RestError> {
        match start::target_held(&self.role, &checked.target_info) {
            Ok(0) => Ok(()),
            Ok(held) => Err(RestError::illegal_argument(format!(
                "target [{}] is not empty, it holds {held} documents: a migration copies \
                 into an empty index; delete and create it again, or name another",
                checked.target
            ))),
            Err(e) => Err(unavailable(e)),
        }
    }

    /// Records the start of migration `id`, which `reserve` queued: it
    /// waits, with no seal moved, for a slot here.
    pub(super) fn enqueue(
        &self,
        id: &str,
        checked: Start,
        control: Arc<Control>,
    ) -> Result<Launched, RestError> {
        let queued = (|| {
            self.empty_target(&checked)?;
            let mut record = self.record_of(id, &checked, None);
            record.queued = true;
            let buckets = self.bucket_count()?;
            bucket::put(
                &*self.store,
                &crate::writer::migrate::bucket::migrations(&self.base),
                buckets,
                &super::ended::entry_of(&record),
            )
            .map_err(unavailable)?;
            match record::create(&*self.store, &self.base, &record).map_err(unavailable)? {
                Some(_) => Ok(record.started_millis),
                None => {
                    super::ended::restore_entry(&*self.store, (&self.base, buckets), id);
                    Err(exists(id))
                }
            }
        })();
        drop(control);
        match queued {
            Ok(started) => {
                self.queue.set_started(id, started);
                self.queue.ready(id);
                // A slot freed while the record was written is taken now.
                self.soon.wake();
                Ok(Launched::Queued)
            }
            Err(e) => {
                self.queue.remove(id);
                Err(e)
            }
        }
    }
}

/// The queue's bounds in `values`: all starts, and one tenant's.
pub(super) fn queue_bounds(values: &dyn oss_types::settings::Source) -> (usize, usize) {
    let size = |setting: &oss_types::settings::LongSetting| {
        usize::try_from(setting.get(values).unwrap_or(setting.default())).unwrap_or(0)
    };
    (size(&MAX_QUEUED), size(&MAX_QUEUED_PER_TENANT))
}
