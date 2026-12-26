//! Writes a migration's target operations through the node's bulk path,
//! retrying what the target refuses with a 429. A 409 is an older state
//! the target already holds a newer one of (the `external_gte` versions
//! of the subset rule), so it is counted, not an error.

use oss_writer::bulk::{Bulk, IdGenerator, ItemResult, Op, doc_status};

use super::super::{RoleTarget, WriterRole};

/// The longest a 429 is waited on, doubling from [`FIRST_WAIT_MILLIS`].
const MAX_WAIT_MILLIS: u64 = 30_000;
/// The first wait after a 429.
const FIRST_WAIT_MILLIS: u64 = 100;
/// Tries of one item before the migration stops.
const MAX_TRIES: u32 = 12;

/// A bulk refusal as a message.
fn described(e: &oss_rest::RestError) -> String {
    match e.as_exception() {
        // ALLOC: error path; one message.
        Some(x) => format!("the target bulk failed ({}): {}", e.status(), x.reason()),
        // ALLOC: error path; one message.
        None => format!("the target bulk failed ({})", e.status()),
    }
}

/// Where a migration's operations go.
pub trait Sink {
    /// Writes `ops`, in order.
    ///
    /// # Errors
    ///
    /// An item the target refused for good: the migration stops.
    fn write(&mut self, ops: &[Op]) -> Result<(), String>;
}

/// What a [`RoleSink`] wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// Items the target applied.
    pub applied: u64,
    /// Items the target already held newer (409).
    pub superseded: u64,
    /// Times a refused item was sent again.
    pub retries: u64,
}

/// A [`Sink`] over the node's bulk path.
pub struct RoleSink<'a> {
    role: &'a WriterRole,
    ids: &'a mut IdGenerator,
    /// What was written so far.
    pub written: Written,
}

impl<'a> RoleSink<'a> {
    /// Writes through `role`, ids from `ids` (never used: every operation
    /// names its id).
    pub fn new(role: &'a WriterRole, ids: &'a mut IdGenerator) -> Self {
        Self {
            role,
            ids,
            written: Written::default(),
        }
    }
}

impl Sink for RoleSink<'_> {
    fn write(&mut self, ops: &[Op]) -> Result<(), String> {
        // ALLOC: one index an operation still to send, at most a bulk.
        let mut pending: Vec<usize> = (0..ops.len()).collect();
        let mut tries = 0u32;
        let mut wait = FIRST_WAIT_MILLIS;
        while !pending.is_empty() {
            // ALLOC: one copy an operation still pending, bounded by bulk_bytes.
            let sending: Vec<Op> = pending
                .iter()
                .filter_map(|n| ops.get(*n).cloned())
                .collect();
            let mut target = RoleTarget::new(self.role);
            let mut run = Bulk::new(&mut target, self.ids, super::super::now_millis(), false);
            run.slice(&sending).map_err(|e| described(&e))?;
            let items = run.finish().map_err(|e| described(&e))?;
            let mut again = Vec::new();
            for (n, item) in pending.iter().zip(items) {
                match (&item.result, doc_status(&item)) {
                    (ItemResult::Written { .. } | ItemResult::Noop { .. }, _) => {
                        self.written.applied = self.written.applied.saturating_add(1);
                    }
                    (_, 409) => {
                        self.written.superseded = self.written.superseded.saturating_add(1);
                    }
                    (_, 429) => again.push(*n),
                    (ItemResult::Failed { status, error }, _) => {
                        // ALLOC: error path; one message.
                        return Err(format!(
                            "the target refused a migrated document ({status}): [{}] {}",
                            error.kind(),
                            error.reason()
                        ));
                    }
                }
            }
            if again.is_empty() {
                break;
            }
            tries = tries.saturating_add(1);
            if tries >= MAX_TRIES {
                // ALLOC: error path; one message.
                return Err(format!(
                    "the target kept refusing {} documents with 429",
                    again.len()
                ));
            }
            self.written.retries = self.written.retries.saturating_add(1);
            std::thread::sleep(std::time::Duration::from_millis(wait));
            wait = wait.saturating_mul(2).min(MAX_WAIT_MILLIS);
            pending = again;
        }
        Ok(())
    }
}
