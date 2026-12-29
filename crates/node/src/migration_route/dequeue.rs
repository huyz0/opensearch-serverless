//! Starting queued migrations as slots free, queueing again a run whose
//! node is gone or whose source's writer moved, and dropping a queued start
//! ended elsewhere (docs/specs/index-migration AC-15, ADR 0220 item 16).
//!
//! The drain runs on the adopter's thread each time it wakes: a run here
//! ended, a start was queued, or its liveness tick. It reads nothing while
//! the queue holds no start it could hand out (none ready and due, or each
//! overlaps a run) or every slot, by the settings last read, is taken. A
//! start that could not begin for a reason that may pass waits its own
//! backoff while its tenant's next start goes, so a free slot never turns
//! into a loop of reads and one start never holds the others back.

use std::sync::Arc;

use oss_writer::bulk::Owner;

use super::launch::{Launched, Prior, Resume, body_of, queue_bounds};
use super::queue::Item;
use super::runner::Control;
use super::{MigrationService, start};
use crate::writer::migrate::bucket;
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::settings::MAX_RUNNING;

/// Tries to start a queued start, or to hand it to its source's writer,
/// before it is written `failed`: with the backoff, about 40 minutes.
const MAX_TRIES: u32 = 12;

/// What became of a queued start taken out of the queue.
enum Taken {
    /// It runs here, ran elsewhere, or ended: nothing more to do.
    Settled,
    /// It could not start for a reason that may pass: back in the queue.
    Again(String),
}

impl MigrationService {
    /// Starts queued runs while a slot is free.
    pub(super) fn drain(&self) {
        let max = |values: &dyn oss_types::settings::Source| {
            usize::try_from(MAX_RUNNING.get(values).unwrap_or(MAX_RUNNING.default())).unwrap_or(0)
        };
        {
            // Nothing is read while no start could be handed out, or every
            // slot is taken by the settings last read; a raise is read at
            // the next start or once a slot frees.
            let running = self.running();
            if !self
                .queue
                .has_pickable(&running, crate::writer::now_millis())
                || running.len() >= max(&*self.cluster.live().current())
            {
                return;
            }
        }
        if let Err(e) = self.cluster.read() {
            oss_obs::warn!(
                "migration queue not drained",
                reason = e.to_string().as_str()
            );
            self.queue.stall(crate::writer::now_millis());
            return;
        }
        self.queue.unstall();
        let max = max(&*self.cluster.live().current());
        loop {
            let item = {
                let mut running = self.running();
                if running.len() >= max {
                    return;
                }
                let Some(item) = self.queue.pick(&running, crate::writer::now_millis()) else {
                    return;
                };
                // ALLOC: one entry a run here, bounded by max_running.
                running.insert(item.id.clone(), Arc::clone(&item.control));
                item
            };
            if let Taken::Again(why) = self.start_queued(&item) {
                self.again(item, &why);
            }
        }
    }

    /// Puts `item` back after a try that left it, then lets its slot go;
    /// once it was tried [`MAX_TRIES`] times its run is written `failed`,
    /// and it is kept if that write did not land.
    fn again(&self, mut item: Item, why: &str) {
        oss_obs::warn!(
            "queued migration not started yet",
            id = item.id.as_str(),
            reason = why
        );
        let id = item.id.clone();
        item.tries = item.tries.saturating_add(1);
        let ended = item.tries >= MAX_TRIES && {
            // ALLOC: error path; one message.
            let why = format!("it was queued and could not start in {MAX_TRIES} tries: {why}");
            self.end_queued(&id, item.started_millis, (Phase::Failed, &why))
        };
        if !ended {
            // Back in the queue before the slot goes, so it is never in
            // neither.
            self.queue.put_back(item, crate::writer::now_millis());
        }
        self.running().remove(&id);
    }

    /// Starts `item`, whose slot is reserved: the reservation is let go
    /// unless its run runs here, or `again` lets it go.
    fn start_queued(&self, item: &Item) -> Taken {
        let release = || {
            self.running().remove(&item.id);
        };
        let (record, at) = match record::read(&*self.store, &self.base, &item.id) {
            Ok(Some(read)) => read,
            Ok(None) => {
                release();
                return Taken::Settled;
            }
            Err(why) => return Taken::Again(why),
        };
        let handing = waits_for_writer(&record, item.started_millis);
        if !self.queued_here(&record, item.started_millis) && !handing {
            // Ended, resumed or queued elsewhere since: not this item's.
            release();
            return Taken::Settled;
        }
        if record.cancel_requested {
            release();
            self.end_queued(
                &item.id,
                item.started_millis,
                (Phase::Cancelled, "cancelled while queued"),
            );
            return Taken::Settled;
        }
        if let Some(info) = self.role.index_info(&record.source) {
            if let Owner::Node(node) = self.role.owner(&info, 0) {
                return self.hand_over(item, record, at, &node);
            }
            if (1..info.shards).any(|s| !matches!(self.role.owner(&info, s), Owner::Local)) {
                // ALLOC: error path; one message.
                return Taken::Again(format!(
                    "a shard of [{}] is written by another node",
                    record.source
                ));
            }
        }
        if handing {
            // Handed over by this node before shard 0 came back here: it
            // waits here again first.
            release();
            return match self.requeue(record, at) {
                Ok(_) => Taken::Settled,
                Err(why) => Taken::Again(why),
            };
        }
        let checked = match start::check(&self.role, &self.aliases, &body_of(&record)) {
            Ok(checked) if checked.source.uuid == record.source_uuid => checked,
            Ok(_) => {
                release();
                // ALLOC: error path; one message.
                let why = format!(
                    "source [{}] was deleted while the run was queued",
                    record.source
                );
                self.end_queued(&item.id, item.started_millis, (Phase::Failed, &why));
                return Taken::Settled;
            }
            // A placement change or a store error may pass: asked again,
            // and written `failed` with why after the tries.
            Err(why) => return Taken::Again(why),
        };
        let prior = Prior::Dequeued(record, at, Arc::clone(&item.control));
        match self.launch(&item.id, checked, prior, Resume::Asked) {
            Ok(Launched::Running | Launched::Queued) => Taken::Settled,
            // A store error, or a record a signal or a rewrite moved before
            // its swap: tried again. The launch let the reservation go.
            Err(e) if e.status() >= 500 => Taken::Again(reason_of(&e)),
            Err(e) => {
                // Refused for good before its record moved: a target written
                // meanwhile.
                // ALLOC: error path; one message.
                let why = format!(
                    "its start was refused once its slot freed: {}",
                    reason_of(&e)
                );
                self.end_queued(&item.id, item.started_millis, (Phase::Failed, &why));
                Taken::Settled
            }
        }
    }

    /// Hands queued `record`, at `at`, to `node`, which writes its source's
    /// shard 0 now: the record is swapped to name no process (still queued,
    /// its start and signals kept), so that node, or the owner of its
    /// bucket if this one stops, may claim it; then that node is asked to.
    fn hand_over(&self, item: &Item, mut record: Record, at: u64, node: &str) -> Taken {
        if record.node.is_some() {
            record.node = None;
            record.ephemeral = None;
            record.queued = true;
            match record::swap(&*self.store, &self.base, at, &record) {
                Ok(Some(_)) => {}
                // ALLOC: error path; one message.
                Ok(None) => return Taken::Again(format!("migration [{}] changed", record.id)),
                Err(why) => return Taken::Again(why),
            }
        }
        match self.role.migration_adopt_remote(node, &item.id) {
            Ok(_) => {
                self.running().remove(&item.id);
                Taken::Settled
            }
            // ALLOC: error path; one message.
            Err(why) => Taken::Again(format!(
                "its source's writer [{node}] did not take it: {why}"
            )),
        }
    }

    /// Whether `record` is a queued start of this process started at
    /// `started`: the mark may be gone (an older build rewrote the record),
    /// the process, the start and the missing seal are not.
    fn queued_here(&self, record: &Record, started: u64) -> bool {
        record.phase == Phase::Copying
            && record.seal.is_none()
            && record.started_millis == started
            && record.node.as_deref() == Some(self.node.as_str())
            && record.ephemeral.as_deref() == Some(self.ephemeral.as_str())
    }

    /// Ends queued migration `id`, started at `started`, at `phase` for
    /// `why`, if its record is still that queued start's: whether it is
    /// settled (ended now, or no longer this start's).
    fn end_queued(&self, id: &str, started: u64, (phase, why): (Phase, &str)) -> bool {
        let Ok(read) = record::read(&*self.store, &self.base, id) else {
            return false;
        };
        let Some((record, at)) = read else {
            return true;
        };
        if !self.queued_here(&record, started) && !waits_for_writer(&record, started) {
            return true;
        }
        let Ok(count) = self.bucket_count() else {
            return false;
        };
        super::ended::end(&*self.store, (&self.base, count), record, at, (phase, why))
    }

    /// Queues `record`'s start, at `at`, here: its node is gone, its
    /// source's writer moved here, or it was lost from this node's queue.
    /// Whether it waits here now.
    ///
    /// # Errors
    ///
    /// Why it is worth asking again: the store, the queue full, a start
    /// check that may pass, or a view of the members that still counts its
    /// node live.
    pub(super) fn requeue(&self, record: Record, at: u64) -> Result<bool, String> {
        let id = record.id.clone();
        if self.queue.holds(&id) || self.running().contains_key(&id) {
            return Ok(true);
        }
        if let (Some(node), Some(ephemeral)) = (&record.node, &record.ephemeral) {
            let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
            let ours = node == &self.node && ephemeral == &self.ephemeral;
            if !ours && super::adopt::is_live(&live, node, ephemeral) {
                // ALLOC: error path; one message.
                return Err(format!("migration [{id}] still waits on [{node}]"));
            }
        }
        // Its source's shards are opened here first, as a takeover's are.
        if let Some(source) = self.role.index_info(&record.source) {
            self.role
                .migration_open_source(&source)
                .map_err(|(why, _)| why)?;
        }
        let checked = match start::check(&self.role, &self.aliases, &body_of(&record)) {
            Ok(checked) if checked.source.uuid == record.source_uuid => checked,
            Ok(_) => {
                let count = self.bucket_count().map_err(|e| reason_of(&e))?;
                // ALLOC: error path; one message.
                let why = format!(
                    "it was queued and could not be queued again: source [{}] was deleted",
                    record.source
                );
                super::ended::end(
                    &*self.store,
                    (&self.base, count),
                    record,
                    at,
                    (Phase::Failed, &why),
                );
                return Ok(false);
            }
            // Asked again by whoever asked: a placement change may pass.
            Err(why) => return Err(why),
        };
        let tenant = self
            .role
            .group_of(&checked.source.name)
            .unwrap_or_else(|| checked.source.name.clone());
        let control = Arc::new(Control::new(
            (&checked.source.uuid, &checked.target_info.uuid),
            checked.wait_for_signal.as_deref(),
            &tenant,
        ));
        self.cluster.read().map_err(|e| e.to_string())?;
        let (total, per_tenant) = queue_bounds(&*self.cluster.live().current());
        let item = Item::new(&id, &tenant, record.started_millis, control);
        // A start that was accepted and waited elsewhere may take up to
        // twice the bounds here, so a node's failover onto a full queue
        // does not fail it; past that, its asker tries again.
        let bounds = (total.max(1).saturating_mul(2), per_tenant.saturating_mul(2));
        match self.queue.push(item, bounds) {
            Ok(()) => {}
            // Another ask queued it meanwhile.
            Err((super::queue::Full::Held, _)) => return Ok(true),
            Err((_, why)) => return Err(why),
        }
        let mut moved = record;
        moved.node = Some(self.node.clone());
        moved.ephemeral = Some(self.ephemeral.clone());
        moved.queued = true;
        let claimed = (|| {
            let count = self.bucket_count().map_err(|e| reason_of(&e))?;
            let Some(_) = record::swap(&*self.store, &self.base, at, &moved)? else {
                // ALLOC: error path; one message.
                return Err(format!(
                    "migration [{id}] changed while it was queued again"
                ));
            };
            let entry = super::ended::entry_of(&moved);
            if let Err(e) = bucket::put(
                &*self.store,
                &crate::writer::migrate::bucket::migrations(&self.base),
                count,
                &entry,
            ) {
                // The owner of its bucket mends the entry from the record.
                oss_obs::warn!(
                    "queued migration's entry not moved",
                    id = id.as_str(),
                    reason = e.as_str()
                );
            }
            Ok(())
        })();
        match claimed {
            Ok(()) => {
                self.queue.ready(&id);
                self.soon.wake();
                Ok(true)
            }
            Err(why) => {
                self.queue.remove(&id);
                Err(why)
            }
        }
    }

    /// Drops queued start `id` once its record ended or names another
    /// process: told by a nudge after a cancel elsewhere.
    pub(super) fn forget_queued(&self, id: &str) {
        let Some(started) = self.queue.started_of(id) else {
            return;
        };
        match record::read(&*self.store, &self.base, id) {
            Ok(Some((record, _)))
                if self.queued_here(&record, started) || waits_for_writer(&record, started) => {}
            Ok(_) => {
                self.queue.remove(id);
            }
            Err(e) => oss_obs::warn!(
                "queued migration not read after a nudge",
                id = id,
                reason = e.as_str()
            ),
        }
    }
}

/// Whether `record` is a queued start started at `started` that its writer
/// handed over and no node has claimed yet.
pub(super) fn waits_for_writer(record: &Record, started: u64) -> bool {
    record.phase == Phase::Copying
        && record.seal.is_none()
        && record.queued
        && record.started_millis == started
        && record.node.is_none()
}

/// The reason a refusal gives.
fn reason_of(e: &oss_rest::RestError) -> String {
    e.as_exception().map_or_else(
        // ALLOC: error path; one message.
        || format!("refused with status {}", e.status()),
        |x| x.reason().to_owned(),
    )
}
