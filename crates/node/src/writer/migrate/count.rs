//! The check a run makes inside its fence, just before the cutover: with
//! every source shard held and every write so far handed to the target, the
//! source's documents the subset matches, counted as an indexed search
//! counts them, must be the target's live documents (ADR 0220 item 10).
//!
//! Both sides refresh into memory and publish nothing, so the check makes
//! no store request; a target shard held by another node is asked over the
//! transport.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

/// What the check compares the source with.
pub struct Check<'a> {
    /// The target index.
    pub target: &'a IndexInfo,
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
        let past = |e: String| {
            if Instant::now() >= deadline {
                HELD_TOO_LONG.to_owned()
            } else {
                e
            }
        };
        let source =
            WriterRole::migrate_count_source(&self.slots, self.check.matching, self.source)
                .map_err(past)?;
        let target = self
            .role
            .migrate_count_target(self.check.target, deadline)
            .map_err(past)?;
        if Instant::now() >= deadline {
            return Err(HELD_TOO_LONG.to_owned());
        }
        if source != target {
            // ALLOC: error path; one message.
            return Err(format!(
                "the check before the cutover failed: target [{}] holds {target} documents, \
                 and source [{}] {source} that the migration moves; nothing was cut over",
                self.check.target.name, self.source
            ));
        }
        self.hooks.cutover()
    }
}

impl WriterRole {
    /// The live root documents of every shard of `index`, each counted
    /// where it is held, waiting for a remote holder until `deadline`.
    ///
    /// # Errors
    ///
    /// A shard not reached or not counted.
    pub fn migrate_count_target(
        &self,
        index: &IndexInfo,
        deadline: Instant,
    ) -> Result<u64, String> {
        let mut total = 0u64;
        for shard in 0..index.shards {
            let n = match self.owner(index, shard) {
                Owner::Local => self.migrate_count_here(index, shard)?,
                Owner::Node(node) => self.routes.count_remote(
                    &node,
                    index,
                    shard,
                    deadline.saturating_duration_since(Instant::now()),
                )?,
            };
            total = total.saturating_add(n);
        }
        Ok(total)
    }

    /// The live root documents of `shard` of `index`, which this node owns:
    /// opened if it is not open yet, refreshed without a publish.
    ///
    /// # Errors
    ///
    /// The shard is not this node's, or its open or refresh failed.
    pub fn migrate_count_here(&self, index: &IndexInfo, shard: u32) -> Result<u64, String> {
        if !matches!(self.owner(index, shard), Owner::Local) {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] is not held here", index.name));
        }
        let slot = self.slot_or_open(index, shard).map_err(|e| e.to_string())?;
        count_slot(&slot, None, &index.name, shard)
    }

    /// The source documents of the held shards `slots` that `matching`
    /// counts, or every live root document without one.
    pub(super) fn migrate_count_source(
        slots: &[Arc<Mutex<ShardSlot>>],
        matching: Option<&MatchCounter<'_>>,
        index: &str,
    ) -> Result<u64, String> {
        let mut total = 0u64;
        for (shard, slot) in slots.iter().enumerate() {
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
    if held.released() || held.failed() || held.moved_to().is_some() {
        // ALLOC: error path; one message.
        return Err(format!(
            "[{index}][{shard}] was let go before it was counted"
        ));
    }
    // ALLOC: error path; one message.
    held.count_now(matching)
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

    fn answer(&self, ask: &CountRequest) -> CountResponse {
        let shard = &ask.shard;
        let Ok(number) = u32::try_from(shard.shard) else {
            return CountResponse::Refused("a negative shard".to_owned());
        };
        let index = match self.role.index_info(&shard.index_name) {
            Some(index) if index.uuid == shard.index_uuid => index,
            // ALLOC: error path; one message.
            _ => {
                return CountResponse::Refused(format!(
                    "no index [{}] of uuid [{}] here",
                    shard.index_name, shard.index_uuid
                ));
            }
        };
        match self.role.migrate_count_here(&index, number) {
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
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}
