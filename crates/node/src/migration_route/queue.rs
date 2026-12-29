//! The starts a node keeps waiting for a free slot once
//! `serverless.migration.max_running` run (docs/specs/index-migration
//! AC-15, ADR 0220 item 16), in memory only: the record of each names this
//! process and says `queued`, so a run whose node is gone is queued again
//! on its source's writer by the owner of its bucket.
//!
//! A slot that frees goes to the tenant with the fewest runs here, then to
//! the one served longest ago; a tenant's own starts go first in, first
//! out. A start that would read or write an index a running run reads or
//! writes waits behind it, and the next start of its tenant goes instead.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::runner::Control;

/// The first wait before a queue that could not read its settings, or a
/// start that could not begin, is tried again; it doubles to
/// [`STALL_MAX_MILLIS`].
const STALL_FIRST_MILLIS: u64 = 1_000;
const STALL_MAX_MILLIS: u64 = 10 * 60 * 1000;

/// The most tenants whose last service the queue remembers once they have
/// nothing waiting; past it the oldest are forgotten.
const MAX_SERVED: usize = 4_096;

/// Which bound refused a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Full {
    /// The node's: `serverless.migration.max_queued`.
    Node,
    /// Its tenant's: `serverless.migration.max_queued_per_tenant`.
    Tenant,
    /// None: a start of the same id waits already.
    Held,
}

/// A start waiting here.
#[derive(Clone)]
pub(super) struct Item {
    /// The migration's id.
    pub id: String,
    /// Its tenant: the source's bucket group, else the source's name.
    pub tenant: String,
    /// When its record says it started: the run this item is for.
    pub started_millis: u64,
    /// The indices it reads and writes, kept as the run's own once it runs.
    pub control: Arc<Control>,
    /// Its record is written, so it may start.
    ready: bool,
    /// Tries to start it that left it here.
    pub tries: u32,
    /// It is not handed out before this time, epoch milliseconds.
    not_before: u64,
}

impl Item {
    /// A start of `id` for `tenant`, not ready until its record is written.
    pub(super) fn new(id: &str, tenant: &str, started_millis: u64, control: Arc<Control>) -> Self {
        Self {
            id: id.to_owned(),
            tenant: tenant.to_owned(),
            started_millis,
            control,
            ready: false,
            tries: 0,
            not_before: 0,
        }
    }
}

/// One tenant's waiting starts.
#[derive(Default)]
struct Line {
    items: VecDeque<Item>,
}

#[derive(Default)]
struct Inner {
    lines: HashMap<String, Line>,
    len: usize,
    /// Starts handed out so far.
    handed: u64,
    /// When each tenant was last served, by the count of starts handed out,
    /// bounded by [`MAX_SERVED`] plus the tenants waiting.
    served: HashMap<String, u64>,
    /// No start is handed out before this time, epoch milliseconds, and
    /// the wait that set it.
    stalled: Option<(u64, u64)>,
}

impl Inner {
    fn served(&self, tenant: &str) -> u64 {
        self.served.get(tenant).copied().unwrap_or(0)
    }

    /// Whether `item` may be handed out at `now` beside `running`.
    fn pickable(item: &Item, running: &HashMap<String, Arc<Control>>, now: u64) -> bool {
        item.ready && item.not_before <= now && !running.values().any(|c| c.overlaps(&item.control))
    }

    /// Takes the line of `tenant` out once it is empty, keeping when it was
    /// served within the bound.
    fn tidy(&mut self, tenant: &str) {
        if self.lines.get(tenant).is_some_and(|l| l.items.is_empty()) {
            self.lines.remove(tenant);
        }
        if self.served.len() > MAX_SERVED {
            let lines = &self.lines;
            let oldest = self
                .served
                .iter()
                .filter(|(t, _)| !lines.contains_key(*t))
                .min_by_key(|(_, at)| **at)
                .map(|(t, _)| t.clone());
            if let Some(oldest) = oldest {
                self.served.remove(&oldest);
            }
        }
    }
}

/// The starts waiting on this node.
#[derive(Default)]
pub(crate) struct Queue {
    inner: Mutex<Inner>,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds `item` at its tenant's end, unless the queue holds `max.0`
    /// starts or its tenant `max.1`: why it was not added.
    pub(super) fn push(
        &self,
        item: Item,
        (total, per_tenant): (usize, usize),
    ) -> Result<(), (Full, String)> {
        let mut inner = self.lock();
        if inner
            .lines
            .values()
            .any(|l| l.items.iter().any(|i| i.id == item.id))
        {
            // ALLOC: error path; one message.
            let why = format!("migration [{}] waits on this node already", item.id);
            return Err((Full::Held, why));
        }
        if inner.len >= total {
            // ALLOC: error path; one message.
            let why = format!("{total} migration starts already wait on this node");
            return Err((Full::Node, why));
        }
        let waiting = inner.lines.get(&item.tenant).map_or(0, |l| l.items.len());
        if waiting >= per_tenant {
            // ALLOC: error path; one message.
            let why = format!(
                "{per_tenant} migration starts of tenant [{}] already wait on this node",
                item.tenant
            );
            return Err((Full::Tenant, why));
        }
        inner.len = inner.len.saturating_add(1);
        // ALLOC: one line a tenant with a start waiting, one item a start,
        // bounded by max_queued.
        inner
            .lines
            .entry(item.tenant.clone())
            .or_default()
            .items
            .push_back(item);
        Ok(())
    }

    /// Puts `item`, which could not start, back at its tenant's head,
    /// whatever the bounds, not to be handed out again before a wait that
    /// doubles with its tries; its tenant's next start goes meanwhile.
    pub(super) fn put_back(&self, mut item: Item, now: u64) {
        item.ready = true;
        let wait = STALL_FIRST_MILLIS
            .saturating_mul(1u64 << item.tries.min(20))
            .min(STALL_MAX_MILLIS);
        item.not_before = now.saturating_add(wait);
        let mut inner = self.lock();
        inner.len = inner.len.saturating_add(1);
        // ALLOC: as in push; the item was handed out of the queue.
        inner
            .lines
            .entry(item.tenant.clone())
            .or_default()
            .items
            .push_front(item);
    }

    /// Sets when the record of the start of `id` says it started.
    pub(super) fn set_started(&self, id: &str, started_millis: u64) {
        let mut inner = self.lock();
        for line in inner.lines.values_mut() {
            if let Some(item) = line.items.iter_mut().find(|i| i.id == id) {
                item.started_millis = started_millis;
                return;
            }
        }
    }

    /// Marks the start of `id` ready: its record is written.
    pub(super) fn ready(&self, id: &str) {
        let mut inner = self.lock();
        for line in inner.lines.values_mut() {
            if let Some(item) = line.items.iter_mut().find(|i| i.id == id) {
                item.ready = true;
                return;
            }
        }
    }

    /// Takes the start of `id` out, if it waits here.
    pub(super) fn remove(&self, id: &str) -> Option<Item> {
        let mut inner = self.lock();
        let (tenant, at) = inner.lines.iter().find_map(|(tenant, line)| {
            line.items
                .iter()
                .position(|i| i.id == id)
                .map(|at| (tenant.clone(), at))
        })?;
        let line = inner.lines.get_mut(&tenant)?;
        let item = line.items.remove(at)?;
        inner.tidy(&tenant);
        inner.len = inner.len.saturating_sub(1);
        Some(item)
    }

    /// When the record of the start of `id`, waiting here, says it started.
    pub(super) fn started_of(&self, id: &str) -> Option<u64> {
        self.lock().lines.values().find_map(|l| {
            l.items
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.started_millis)
        })
    }

    /// Whether the start of `id` waits here.
    pub(super) fn holds(&self, id: &str) -> bool {
        self.lock()
            .lines
            .values()
            .any(|l| l.items.iter().any(|i| i.id == id))
    }

    /// The id of a waiting start that reads or writes an index `control`
    /// does.
    pub(super) fn overlapping(&self, control: &Control) -> Option<String> {
        self.lock().lines.values().find_map(|l| {
            l.items
                .iter()
                .find(|i| i.control.overlaps(control))
                .map(|i| i.id.clone())
        })
    }

    /// How many starts wait.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lock().len
    }

    /// Whether a start may be handed out at `now` beside `running`: one is
    /// ready, due, and overlaps no running run, and the queue is not
    /// stalled. Reads nothing.
    pub(super) fn has_pickable(&self, running: &HashMap<String, Arc<Control>>, now: u64) -> bool {
        let inner = self.lock();
        !inner.stalled.is_some_and(|(until, _)| now < until)
            && inner
                .lines
                .values()
                .any(|l| l.items.iter().any(|i| Inner::pickable(i, running, now)))
    }

    /// Takes the next start out, given the runs `running` here: of the
    /// tenants with a start that may be handed out, the one with the fewest
    /// runs here, then the one served longest ago. None while stalled at
    /// `now`.
    pub(super) fn pick(&self, running: &HashMap<String, Arc<Control>>, now: u64) -> Option<Item> {
        let mut inner = self.lock();
        if inner.stalled.is_some_and(|(until, _)| now < until) {
            return None;
        }
        let runs = |tenant: &str| running.values().filter(|c| c.tenant == tenant).count();
        let (tenant, at) = inner
            .lines
            .iter()
            .filter_map(|(tenant, line)| {
                let at = line
                    .items
                    .iter()
                    .position(|i| Inner::pickable(i, running, now))?;
                Some(((runs(tenant), inner.served(tenant), tenant.clone()), at))
            })
            .min_by(|a, b| a.0.cmp(&b.0))
            .map(|((_, _, tenant), at)| (tenant, at))?;
        inner.handed = inner.handed.saturating_add(1);
        let handed = inner.handed;
        // ALLOC: one entry a tenant served, bounded by MAX_SERVED plus those waiting.
        inner.served.insert(tenant.clone(), handed);
        let item = inner.lines.get_mut(&tenant)?.items.remove(at)?;
        inner.tidy(&tenant);
        inner.len = inner.len.saturating_sub(1);
        Some(item)
    }

    /// Holds every start back for a wait that doubles each time, after the
    /// settings could not be read.
    pub(super) fn stall(&self, now: u64) {
        let mut inner = self.lock();
        let wait = inner
            .stalled
            .map_or(STALL_FIRST_MILLIS, |(_, w)| w.saturating_mul(2))
            .min(STALL_MAX_MILLIS);
        inner.stalled = Some((now.saturating_add(wait), wait));
    }

    /// Lifts a stall once the settings were read.
    pub(super) fn unstall(&self) {
        self.lock().stalled = None;
    }

    /// How long until the queue's stall, or a start put back, falls due:
    /// none when nothing waits for a time still ahead, so a due start
    /// behind full slots never wakes the adopter again.
    pub(super) fn next(&self, now: u64) -> Option<Duration> {
        let inner = self.lock();
        let stall = inner.stalled.map(|(until, _)| until);
        let items = inner
            .lines
            .values()
            .flat_map(|l| l.items.iter().map(|i| i.not_before));
        stall
            .into_iter()
            .chain(items)
            .filter(|at| *at > now)
            .min()
            .map(|at| Duration::from_millis(at.saturating_sub(now)))
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
