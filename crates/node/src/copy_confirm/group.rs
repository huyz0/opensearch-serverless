//! Group commit of holdings adds: concurrent confirmations that each
//! record one shard share one [`Holdings::apply`] and one
//! [`Holdings::owned`] read, so a burst of confirmations costs one swap a
//! chunk touched and one owner read a batch, not one of each a shard. A
//! batch holds at most the confirmations in flight at once.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use oss_blob::BlobError;
use oss_cluster::holdings::{Holdings, HoldingsError, HoldingsResult};
use oss_format::check_holding_line;

/// The batch being gathered, the one being written, and the results of
/// batches written that callers have not collected yet.
#[derive(Default)]
struct Group {
    /// Names waiting for the next batch.
    pending: Vec<String>,
    /// The number of the batch `pending` will be.
    next: u64,
    /// Whether a caller is writing a batch now.
    leading: bool,
    /// Each written batch's result and how many callers have yet to read
    /// it; removed when the last one has.
    results: BTreeMap<u64, (HoldingsResult<bool>, usize)>,
    /// Callers in each batch, `pending`'s included.
    waiters: BTreeMap<u64, usize>,
}

/// Records shards in a process's holdings record, batching concurrent
/// callers: the first caller to find no batch being written writes every
/// name gathered so far, then reads whether the record is still owned,
/// and each caller returns its own batch's result.
pub struct GroupRecord {
    holdings: Arc<Holdings>,
    group: Mutex<Group>,
    written: Condvar,
}

impl GroupRecord {
    /// Records through `holdings`.
    #[must_use]
    pub fn new(holdings: Arc<Holdings>) -> Self {
        Self {
            holdings,
            group: Mutex::new(Group::default()),
            written: Condvar::new(),
        }
    }

    /// The record this writes to.
    #[must_use]
    pub fn holdings(&self) -> &Arc<Holdings> {
        &self.holdings
    }

    /// How many names wait for the next batch.
    #[cfg(test)]
    pub(super) fn pending_len(&self) -> usize {
        self.lock().pending.len()
    }

    /// Whether no batch result or waiter is left behind.
    #[cfg(test)]
    pub(super) fn is_settled(&self) -> bool {
        let group = self.lock();
        group.results.is_empty() && group.waiters.is_empty() && !group.leading
    }

    /// Records `shard` (a record line: the shard's name, then its index's
    /// when known), alone or with the names other callers record at
    /// the same time, and returns once the batch holding it is written and
    /// the owner register read after the write: `Ok(true)` while this
    /// process still owns the record. A name already recorded costs no
    /// write but still joins a batch for its owner read.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a name the record cannot hold, alone,
    /// before it joins a batch; otherwise the batch's error, which every
    /// caller in it gets: after it, `shard` may or may not be recorded.
    pub fn add(&self, shard: &str) -> HoldingsResult<bool> {
        check_holding_line(shard).map_err(HoldingsError::Refused)?;
        let mut group = self.lock();
        let mine = group.next;
        // ALLOC: one name a caller waiting, bounded by the callers.
        group.pending.push(shard.to_owned());
        // ALLOC: one entry a batch with callers waiting.
        let count = group.waiters.entry(mine).or_insert(0);
        *count = count.saturating_add(1);
        loop {
            if let Some(result) = take(&mut group, mine) {
                return result;
            }
            if !group.leading && group.next == mine {
                group.leading = true;
                group.next = mine.saturating_add(1);
                let names = std::mem::take(&mut group.pending);
                drop(group);
                let mut lead = Lead {
                    record: self,
                    batch: mine,
                    result: None,
                };
                lead.result = Some(self.write(&names));
                drop(lead);
                group = self.lock();
                continue;
            }
            group = self
                .written
                .wait(group)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Writes one batch, then reads the owner register.
    fn write(&self, names: &[String]) -> HoldingsResult<bool> {
        // ALLOC: one reference a name of the batch.
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        self.holdings.apply(&refs, &[])?;
        self.holdings.owned()
    }

    fn lock(&self) -> MutexGuard<'_, Group> {
        self.group.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The leader of one batch: when dropped, on return or on unwind, files
/// the batch's result (a store error when the write panicked), lets the
/// next batch lead and wakes every waiter, so a panic never strands one.
struct Lead<'a> {
    record: &'a GroupRecord,
    batch: u64,
    result: Option<HoldingsResult<bool>>,
}

impl Drop for Lead<'_> {
    fn drop(&mut self) {
        let result = self
            .result
            .take()
            .unwrap_or(Err(HoldingsError::Store(BlobError::Unavailable)));
        let mut group = self.record.lock();
        group.leading = false;
        let mut callers = group.waiters.remove(&self.batch).unwrap_or(0);
        if std::thread::panicking() {
            // The leader unwinds and will not read its own result.
            callers = callers.saturating_sub(1);
        }
        if callers > 0 {
            // ALLOC: one entry a written batch until its callers read it.
            group.results.insert(self.batch, (result, callers));
        }
        drop(group);
        self.record.written.notify_all();
    }
}

/// Batch `batch`'s result for one caller, forgetting it after its last.
fn take(group: &mut Group, batch: u64) -> Option<HoldingsResult<bool>> {
    let (result, left) = group.results.get_mut(&batch)?;
    let result = result.clone();
    *left = left.saturating_sub(1);
    if *left == 0 {
        group.results.remove(&batch);
    }
    Some(result)
}
