//! The slowest recent searches a node keeps, with where their time went
//! (`docs/specs/query-insights`): bounded windows of top lists for three
//! metrics and the worst searches of the heaviest tenants. Memory only; a
//! search that makes no list is dropped before it is built.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The longest start of a body a record keeps, in bytes.
pub const BODY_CAP: usize = 2_048;

thread_local! {
    static BODY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Ends the note of a body when dropped, so a search that panics leaves none
/// behind.
pub struct BodyNote;

impl Drop for BodyNote {
    fn drop(&mut self) {
        BODY.with(|b| *b.borrow_mut() = None);
    }
}

/// Starts noting the start of the body this thread reads next, until the
/// returned guard is dropped; [`take_body`] reads it.
#[must_use]
pub fn arm_body() -> BodyNote {
    BODY.with(|b| *b.borrow_mut() = Some(String::new())); // ALLOC: empty, grows to BODY_CAP.
    BodyNote
}

/// Notes a chunk of the body being read, up to [`BODY_CAP`] bytes in all; a
/// thread not armed notes nothing.
pub fn note_body(chunk: &[u8]) {
    BODY.with(|b| {
        if let Some(text) = b.borrow_mut().as_mut() {
            let room = BODY_CAP.saturating_sub(text.len());
            if room > 0 {
                let part = chunk.get(..room.min(chunk.len())).unwrap_or_default();
                text.push_str(&String::from_utf8_lossy(part));
                // A byte that is not text becomes a longer mark: cut by output.
                let mut end = text.len().min(BODY_CAP);
                while !text.is_char_boundary(end) {
                    end = end.saturating_sub(1);
                }
                text.truncate(end);
                super::insights_live::body_noted(text);
            }
        }
    });
}

/// What was noted since [`arm_body`], and stops noting.
#[must_use]
pub fn take_body() -> String {
    let mut text = BODY.with(|b| b.borrow_mut().take()).unwrap_or_default();
    text.shrink_to_fit();
    text
}

/// The worst searches kept for one tenant in one window.
const WORST_PER_TENANT: usize = 3;

/// What a search is ranked by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// The time the node took.
    Latency,
    /// The thread time spent waiting on the object store.
    Io,
    /// The bytes read from the object store.
    Bytes,
}

impl Metric {
    /// The metric a `type` parameter names, none for one not kept.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "latency" => Some(Self::Latency),
            "io" => Some(Self::Io),
            "bytes" => Some(Self::Bytes),
            _ => None,
        }
    }

    /// Its name in the `type` parameter and the answer.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Latency => "latency",
            Self::Io => "io",
            Self::Bytes => "bytes",
        }
    }

    const fn slot(self) -> usize {
        match self {
            Self::Latency => 0,
            Self::Io => 1,
            Self::Bytes => 2,
        }
    }
}

/// One search, summarised.
#[derive(Clone, Debug, Default)]
pub struct Record {
    /// Wall clock, milliseconds since the epoch, when it was answered.
    pub at_millis: u64,
    /// The node that answered it.
    pub node_id: String,
    /// The node's whole time.
    pub took_nanos: u64,
    /// Time before the fan-out over shards.
    pub coordinate_nanos: u64,
    /// The fan-out over shards.
    pub shard_wait_nanos: u64,
    /// The merge after the shards.
    pub reduce_nanos: u64,
    /// `memory`, `store` or `cold_open`.
    pub source: &'static str,
    /// Thread time waiting on the object store.
    pub store_nanos: u64,
    /// Object store GETs, ranged ones, and HEADs.
    pub gets: u64,
    /// Ranged GETs.
    pub get_ranges: u64,
    /// HEADs.
    pub heads: u64,
    /// Bytes read from the object store.
    pub bytes: u64,
    /// The HTTP status it was answered with.
    pub status: u16,
    /// The index expression, cut.
    pub indices: String,
    /// The tenant of its index, empty when none.
    pub tenant: String,
    /// The `X-Opaque-Id` header, cut, empty when none.
    pub opaque_id: String,
    /// The request's trace id, empty when it has none.
    pub trace_id: String,
    /// The start of the body, cut.
    pub body: String,
}

impl Record {
    /// What `metric` ranks this record by.
    #[must_use]
    pub const fn value(&self, metric: Metric) -> u64 {
        match metric {
            Metric::Latency => self.took_nanos,
            Metric::Io => self.store_nanos,
            Metric::Bytes => self.bytes,
        }
    }
}

/// What the settings say, read once for a record.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long a window lasts.
    pub window_millis: u64,
    /// Closed windows kept.
    pub windows: usize,
    /// Records kept for each metric.
    pub top_n: usize,
    /// Tenants with a list.
    pub tenants: usize,
}

/// What a search measured, enough to tell whether it is kept.
#[derive(Clone, Copy, Debug)]
pub struct Probe<'a> {
    /// The ranking values, by [`Metric`].
    pub values: [u64; 3],
    /// Its tenant, empty when none.
    pub tenant: &'a str,
}

struct Tenant {
    worst: Vec<Arc<Record>>,
}

#[derive(Default)]
struct Window {
    start: u64,
    tops: [Vec<Arc<Record>>; 3],
    tenants: HashMap<String, Tenant>,
    /// The lowest worst-search latency of any tracked tenant, while the map
    /// is full.
    weakest: u64,
}

impl Window {
    fn top_keeps(&self, metric: Metric, value: u64, top_n: usize) -> bool {
        if value == 0 {
            return false;
        }
        let list = &self.tops[metric.slot()];
        list.len() < top_n || list.last().is_none_or(|r| value > r.value(metric))
    }

    fn tenant_keeps(&self, probe: &Probe<'_>, limits: &Limits) -> bool {
        if limits.tenants == 0 || probe.tenant.is_empty() {
            return false;
        }
        let latency = probe.values[Metric::Latency.slot()];
        match self.tenants.get(probe.tenant) {
            Some(t) => {
                t.worst.len() < WORST_PER_TENANT
                    || t.worst
                        .last()
                        .is_none_or(|r| latency > r.value(Metric::Latency))
            }
            None => self.tenants.len() < limits.tenants || latency > self.weakest,
        }
    }

    fn keeps(&self, probe: &Probe<'_>, limits: &Limits) -> bool {
        [Metric::Latency, Metric::Io, Metric::Bytes]
            .iter()
            .any(|m| self.top_keeps(*m, probe.values[m.slot()], limits.top_n))
            || self.tenant_keeps(probe, limits)
    }

    fn insert_sorted(list: &mut Vec<Arc<Record>>, rec: &Arc<Record>, metric: Metric, cap: usize) {
        let v = rec.value(metric);
        let at = list.partition_point(|r| r.value(metric) >= v);
        list.insert(at, Arc::clone(rec));
        list.truncate(cap);
    }

    fn insert(&mut self, rec: &Arc<Record>, limits: &Limits) {
        for m in [Metric::Latency, Metric::Io, Metric::Bytes] {
            if self.top_keeps(m, rec.value(m), limits.top_n) {
                Self::insert_sorted(&mut self.tops[m.slot()], rec, m, limits.top_n);
            }
        }
        let probe = Probe {
            values: [rec.took_nanos, rec.store_nanos, rec.bytes],
            tenant: &rec.tenant,
        };
        if !self.tenant_keeps(&probe, limits) {
            return;
        }
        // A limit lowered since is met here, one tenant at a time.
        while !self.tenants.contains_key(&rec.tenant) && self.tenants.len() >= limits.tenants {
            let weakest = self
                .tenants
                .iter()
                .min_by_key(|(_, t)| t.worst.first().map_or(0, |r| r.took_nanos))
                .map(|(k, _)| k.clone()); // ALLOC: one tenant name, on an eviction.
            match weakest {
                Some(k) => self.tenants.remove(&k),
                None => break,
            };
        }
        let tenant = self
            .tenants
            .entry(rec.tenant.clone()) // ALLOC: one tenant name, on a new tenant.
            .or_insert_with(|| Tenant { worst: Vec::new() });
        Self::insert_sorted(&mut tenant.worst, rec, Metric::Latency, WORST_PER_TENANT);
        self.weakest = if self.tenants.len() >= limits.tenants {
            self.tenants
                .values()
                .map(|t| t.worst.first().map_or(0, |r| r.took_nanos))
                .min()
                .unwrap_or(0)
        } else {
            0
        };
    }

    fn records(&self) -> impl Iterator<Item = &Arc<Record>> {
        self.tops
            .iter()
            .flatten()
            .chain(self.tenants.values().flat_map(|t| t.worst.iter()))
    }
}

#[derive(Default)]
struct State {
    current: Window,
    closed: VecDeque<Window>,
}

/// Which records a read wants.
#[derive(Clone, Copy, Debug, Default)]
pub struct Filter<'a> {
    /// Only this tenant's.
    pub tenant: Option<&'a str>,
    /// Only those sent with this `X-Opaque-Id`.
    pub opaque_id: Option<&'a str>,
    /// Only those of this trace.
    pub trace_id: Option<&'a str>,
}

/// The windows of one node.
#[derive(Default)]
pub struct Insights {
    state: Mutex<State>,
}

impl Insights {
    /// Empty windows.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rotate(st: &mut State, now_millis: u64, limits: &Limits) {
        if now_millis.saturating_sub(st.current.start) >= limits.window_millis {
            let old = std::mem::replace(
                &mut st.current,
                Window {
                    start: now_millis,
                    ..Window::default()
                },
            );
            if limits.windows > 0 && (!old.tops[0].is_empty() || !old.tenants.is_empty()) {
                st.closed.push_front(old);
            }
        }
        st.closed.truncate(limits.windows);
    }

    /// Keeps the search `build` makes if it makes a list of the window at
    /// `now`; `build` is not called otherwise, and is called outside the lock.
    pub fn offer(
        &self,
        now_millis: u64,
        limits: &Limits,
        probe: &Probe<'_>,
        build: impl FnOnce() -> Record,
    ) {
        {
            let mut st = self.lock();
            Self::rotate(&mut st, now_millis, limits);
            if !st.current.keeps(probe, limits) {
                return;
            }
        }
        let rec = Arc::new(build()); // ALLOC: one record, only when it makes a list.
        let mut st = self.lock();
        Self::rotate(&mut st, now_millis, limits);
        st.current.insert(&rec, limits);
    }

    /// The kept records for `metric` that match `filter`, worst first, at
    /// most `size`; windows older than the settings keep are not read.
    #[must_use]
    pub fn top(
        &self,
        now_millis: u64,
        limits: &Limits,
        metric: Metric,
        filter: &Filter<'_>,
        size: usize,
    ) -> Vec<Arc<Record>> {
        let span = limits
            .window_millis
            .saturating_mul(u64::try_from(limits.windows).unwrap_or(0).saturating_add(1));
        // The lock is held to copy pointers only.
        let all: Vec<Arc<Record>> = {
            let st = self.lock();
            std::iter::once(&st.current)
                .chain(st.closed.iter())
                .filter(|w| now_millis.saturating_sub(w.start) < span)
                .flat_map(|w| w.records().map(Arc::clone))
                .collect() // ALLOC: the kept pointers, bounded by the limits.
        };
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<Arc<Record>> = all
            .into_iter()
            .filter(|rec| {
                filter.tenant.is_none_or(|t| rec.tenant == t)
                    && filter.opaque_id.is_none_or(|o| rec.opaque_id == o)
                    && filter.trace_id.is_none_or(|t| rec.trace_id == t)
                    && seen.insert(Arc::as_ptr(rec).addr())
            })
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.value(metric)));
        out.truncate(size);
        out
    }
}

#[cfg(test)]
#[path = "insights_tests.rs"]
mod tests;
