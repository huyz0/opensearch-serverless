//! The check a run makes inside its fence, just before the cutover: with
//! every source shard held and every write so far handed to the target, the
//! source's documents the subset matches, counted as an indexed search
//! counts them, must be the target's live documents (ADR 0220 item 10).
//!
//! Before each fence try every target shard is opened where it is owned and
//! both sides are refreshed, so inside the hold a shard that is not open is
//! refused rather than opened, the refreshes flush only the last round, and
//! the check makes no store request; a target shard held by another node is
//! asked over the transport. A count that fails for any other reason than a
//! difference tries the fence again. The check is cardinality only: it finds
//! a lost or an extra document, not a changed one.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_transport::actions::migrate::{CountRequest, CountResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_writer::bulk::{IndexInfo, Owner};
use oss_writer::index::DirectoryReader;

use super::super::slot::ShardSlot;
use super::super::{WriterRole, lock};
use super::run::{HELD_TOO_LONG, RunHooks};

/// Counts the source documents a subset matches on one shard's reader.
pub type MatchCounter<'a> = dyn Fn(&DirectoryReader) -> Result<u64, String> + Sync + 'a;

/// How long the count before a fence try waits for a target shard's
/// holder, which may open the shard.
const WARM_WAIT: Duration = Duration::from_secs(30);

/// What the check compares the source with.
pub struct Check<'a> {
    /// The target index.
    pub target: &'a IndexInfo,
    /// The run's generation, sealed into the target at the cutover; none
    /// seals nothing.
    pub generation: Option<u64>,
    /// Counts the documents the subset matches on a source shard; none
    /// counts every live root document, for a whole-index run.
    pub matching: Option<&'a MatchCounter<'a>>,
}

/// A run's hooks with the check made just before their cutover.
pub(super) struct Checked<'a> {
    /// The run's own hooks.
    pub hooks: &'a dyn RunHooks,
    /// The role the run is on.
    pub role: &'a WriterRole,
    /// What is compared.
    pub check: &'a Check<'a>,
    /// The source's name, for messages.
    pub source: &'a str,
    /// The source's shards, in order, each held by the fence when counted.
    pub slots: Vec<Arc<Mutex<ShardSlot>>>,
    /// The deadline of the fence being tried.
    pub deadline: Cell<Instant>,
    /// Why the last count could not be made, which tried the fence again.
    pub failed: RefCell<Option<String>>,
}

impl Checked<'_> {
    /// Opens every target shard where it is owned and refreshes both sides,
    /// before a fence try takes its deadline.
    ///
    /// # Errors
    ///
    /// A shard not opened, reached or refreshed: kept as the last failure.
    pub(super) fn warm(&self) -> Result<(), String> {
        let far = Instant::now()
            .checked_add(WARM_WAIT)
            .unwrap_or_else(Instant::now);
        let warmed = WriterRole::migrate_count_source(&self.slots, None, self.source, None)
            .and_then(|_| self.role.migrate_count_target(self.check.target, far, true));
        // A try's failure is its own: one that counted clears the last.
        self.failed.replace(warmed.as_ref().err().cloned());
        warmed.map(|_| ())
    }

    /// Why the last count could not be made, if one could not.
    pub(super) fn last_failure(&self) -> Option<String> {
        self.failed.borrow().clone()
    }
}

impl RunHooks for Checked<'_> {
    fn caught_up(&self, copied: u64, tail: u64) -> Result<(), String> {
        self.hooks.caught_up(copied, tail)
    }

    fn cancelled(&self) -> bool {
        self.hooks.cancelled()
    }

    fn may_copy(&self) -> bool {
        self.hooks.may_copy()
    }

    fn copied(&self) {
        self.hooks.copied();
    }

    fn may_fence(&self) -> bool {
        self.hooks.may_fence()
    }

    fn cutover(&self) -> Result<(), String> {
        let deadline = self.deadline.get();
        let counted = WriterRole::migrate_count_source(
            &self.slots,
            self.check.matching,
            self.source,
            Some(deadline),
        )
        .and_then(|source| {
            let target = self
                .role
                .migrate_count_target(self.check.target, deadline, false)?;
            Ok((source, target))
        });
        let (source, target) = match counted {
            Ok(both) => both,
            Err(e) => {
                // Not a difference: the fence is tried again.
                self.failed.replace(Some(e));
                return Err(HELD_TOO_LONG.to_owned());
            }
        };
        oss_obs::info!(
            "migration counted before its cutover",
            source = self.source,
            target = self.check.target.name.as_str(),
            source_count = source,
            target_count = target
        );
        if source != target {
            // ALLOC: error path; one message.
            return Err(format!(
                "the check before the cutover failed: source [{}] has {source} documents the \
                 migration moves, target [{}] holds {target}; nothing was cut over",
                self.source, self.check.target.name
            ));
        }
        if Instant::now() >= deadline {
            return Err(HELD_TOO_LONG.to_owned());
        }
        // Sealed before an alias moves, so no copy or tail bulk of this
        // run still on the wire lands once the target takes client
        // writes. The fence is not tried again after a seal was tried: a
        // seal whose answer was lost may have landed, and the run's own
        // catch-up would then be refused. Its retries stop at the
        // deadline; one begun before it may pass it by a request.
        if let Some(generation) = self.check.generation {
            match self
                .role
                .seal_migration(&self.check.target.uuid, generation, deadline)
            {
                Ok(true) => {}
                Ok(false) => {
                    // ALLOC: error path; one message.
                    return Err(format!(
                        "another migration into [{}] started, which ended this one",
                        self.check.target.name
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        self.hooks.cutover()
    }
}

/// Refuses once `deadline`, when there is one, has passed.
fn in_time(deadline: Option<Instant>) -> Result<(), String> {
    match deadline {
        Some(d) if Instant::now() >= d => Err("the count ran past the fence's hold".to_owned()),
        _ => Ok(()),
    }
}

impl WriterRole {
    /// The live root documents of every shard of `index`, each counted
    /// where it is held, by `deadline`; with `open`, a shard owned but not
    /// open is opened to be counted, and without it refused.
    ///
    /// # Errors
    ///
    /// A shard not reached, not open, or not counted, or the deadline past.
    pub fn migrate_count_target(
        &self,
        index: &IndexInfo,
        deadline: Instant,
        open: bool,
    ) -> Result<u64, String> {
        let mut total = 0u64;
        for shard in 0..index.shards {
            in_time(Some(deadline))?;
            let n = match self.owner(index, shard) {
                Owner::Local => self.migrate_count_here(index, shard, open)?,
                Owner::Node(node) => self.routes.count_remote(
                    &node,
                    index,
                    shard,
                    deadline.saturating_duration_since(Instant::now()),
                    open,
                )?,
            };
            total = total.saturating_add(n);
        }
        Ok(total)
    }

    /// The live root documents of `shard` of `index`, which this node owns,
    /// refreshed without a publish; with `open`, opened if it is not open.
    ///
    /// # Errors
    ///
    /// The shard is not this node's, not open without `open`, or its open
    /// or refresh failed.
    pub fn migrate_count_here(
        &self,
        index: &IndexInfo,
        shard: u32,
        open: bool,
    ) -> Result<u64, String> {
        if !matches!(self.owner(index, shard), Owner::Local) {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] is not held here", index.name));
        }
        let slot = if open {
            self.slot_or_open(index, shard).map_err(|e| e.to_string())?
        } else {
            self.slot(&index.uuid, shard)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("[{}][{shard}] is not open here", index.name))?
        };
        count_slot(&slot, None, &index.name, shard)
    }

    /// The source documents of the held shards `slots` that `matching`
    /// counts, or every live root document without one, by `deadline`.
    pub(super) fn migrate_count_source(
        slots: &[Arc<Mutex<ShardSlot>>],
        matching: Option<&MatchCounter<'_>>,
        index: &str,
        deadline: Option<Instant>,
    ) -> Result<u64, String> {
        let mut total = 0u64;
        for (shard, slot) in slots.iter().enumerate() {
            in_time(deadline)?;
            let shard = u32::try_from(shard).unwrap_or(u32::MAX);
            total = total.saturating_add(count_slot(slot, matching, index, shard)?);
        }
        Ok(total)
    }
}

fn count_slot(
    slot: &Arc<Mutex<ShardSlot>>,
    matching: Option<&MatchCounter<'_>>,
    index: &str,
    shard: u32,
) -> Result<u64, String> {
    let mut held = lock(slot);
    if held.released() || held.failed() || held.asleep() || held.moved_to().is_some() {
        // ALLOC: error path; one message.
        return Err(format!(
            "[{index}][{shard}] was let go before it was counted"
        ));
    }
    held.count_now(matching)
        // ALLOC: error path; one message.
        .map_err(|e| format!("[{index}][{shard}] could not be counted: {e}"))
}

/// Answers a migration's count of a target shard this node holds.
pub struct CountHandler {
    role: Arc<WriterRole>,
}

impl CountHandler {
    /// A handler counting shards held by `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }

    /// The answer to `ask`.
    #[must_use]
    pub fn answer(&self, ask: &CountRequest) -> CountResponse {
        let shard = &ask.shard;
        let Ok(number) = u32::try_from(shard.shard) else {
            return CountResponse::Refused("a negative shard".to_owned());
        };
        let index = match self.role.index_info(&shard.index_name) {
            Some(index) if index.uuid == shard.index_uuid => index,
            _ => {
                // ALLOC: error path; one message.
                return CountResponse::Refused(format!(
                    "no index [{}] of uuid [{}] here",
                    shard.index_name, shard.index_uuid
                ));
            }
        };
        match self.role.migrate_count_here(&index, number, ask.open) {
            Ok(n) => CountResponse::Counted(n),
            Err(why) => CountResponse::Refused(why),
        }
    }
}

impl Handler for CountHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = CountRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad count request: {e}"), "BAD_REQUEST")
        })?;
        self.answer(&ask).write(out).map_err(|_| {
            RemoteException::status(
                "the count could not be written: past the wire's range or its size",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}
