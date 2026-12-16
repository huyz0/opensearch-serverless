//! The searches running now on this node (`docs/specs/query-insights-live`):
//! a table of in-flight `_search` requests, keyed by a counter and bounded,
//! and the answer of `GET /_insights/live_queries` built from it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use oss_blob::S3Op;
use oss_blob::cost::{Part, RequestCost};
use oss_rest::peer::Peer;
use oss_rest::write_json_str;

use super::insights::Filter;
use super::stop::Control;

#[path = "insights_live_tasks.rs"]
mod tasks;

#[path = "search_disconnect.rs"]
pub mod disconnect;

/// Where the task numbers of searches begin: above every by-query number
/// (those count up from the start time in milliseconds) and below 2^53, so a
/// JSON client reads one exactly.
const TASK_BASE: u64 = 1 << 52;

/// What the table keeps of one running search.
struct Entry {
    started: Instant,
    at_millis: u64,
    indices: String,
    tenant: String,
    opaque_id: String,
    trace_id: String,
    body: String,
    tally: Option<Arc<RequestCost>>,
    msearch: bool,
    /// The user that sent it; none for a search nobody owns.
    owner: Option<String>,
    /// What cancels it; none for a search that cannot be.
    control: Option<Arc<Control>>,
    /// Its client's connection, for the disconnect sweep.
    peer: Option<Peer>,
    cancelled_at: Option<u64>,
    /// The sweep found its client gone and cancelled it.
    disconnected: bool,
}

/// What a search says about itself when it starts.
#[derive(Default)]
pub struct Start {
    /// Wall clock, ms since the epoch.
    pub at_millis: u64,
    /// The index expression, cut.
    pub indices: String,
    /// The tenant of its index, cut, empty when none.
    pub tenant: String,
    /// The `X-Opaque-Id` header, cut, empty when none.
    pub opaque_id: String,
    /// The request's trace id, empty when it has none.
    pub trace_id: String,
    /// The search's request tally, to read what it has done so far.
    pub tally: Option<Arc<RequestCost>>,
    /// An `_msearch`, which is one task of its own action.
    pub msearch: bool,
    /// The user that sent it, as a task's owner.
    pub owner: Option<String>,
    /// What cancels it, by task id or when its client goes.
    pub control: Option<Arc<Control>>,
    /// Its client's connection.
    pub peer: Option<Peer>,
}

thread_local! {
    static NOTE: RefCell<Option<(Arc<LiveTable>, u64)>> = const { RefCell::new(None) };
}

/// The running searches of one node.
pub struct LiveTable {
    next: AtomicU64,
    untracked: AtomicU64,
    /// Searches the sweep cancelled because their client went.
    disconnected: AtomicU64,
    /// Added to a counter value to make a task number: the base and this
    /// node's start time, so a number does not name a search of an earlier
    /// process.
    origin: u64,
    entries: Mutex<HashMap<u64, Entry>>,
}

impl Default for LiveTable {
    fn default() -> Self {
        // The start time in seconds (20 bits, about 12 days) above a 31 bit
        // counter: a restart within the wrap never reuses a number.
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| (d.as_secs() & 0xF_FFFF) << 31);
        Self {
            next: AtomicU64::new(0),
            untracked: AtomicU64::new(0),
            disconnected: AtomicU64::new(0),
            origin: TASK_BASE.saturating_add(started),
            entries: Mutex::new(HashMap::new()),
        }
    }
}

/// A running search in the table, taken out of it when dropped.
pub struct Running {
    tracked: Option<(Arc<LiveTable>, u64)>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some((table, id)) = self.tracked.take() {
            NOTE.with(|n| {
                let mut note = n.borrow_mut();
                if note.as_ref().is_some_and(|(_, held)| *held == id) {
                    *note = None;
                }
            });
            table.lock().remove(&id);
        }
    }
}

/// Tells the table the start of the body this thread has read, for the search
/// it is tracking; a thread tracking none does nothing.
pub fn body_noted(text: &str) {
    let held = NOTE.with(|n| n.borrow().clone());
    if let Some((table, id)) = held
        && let Some(entry) = table.lock().get_mut(&id)
    {
        entry.body.clear();
        entry.body.push_str(text);
    }
}

impl LiveTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts a search in the table unless `max` are in it already (it is then
    /// counted, and runs untracked); the guard takes it out. The thread that
    /// holds the guard reports the body it reads.
    pub fn begin(self: &Arc<Self>, max: usize, start: impl FnOnce() -> Start) -> Running {
        if max == 0 {
            return Running { tracked: None };
        }
        if self.len() >= max {
            self.untracked.fetch_add(1, Ordering::Relaxed);
            return Running { tracked: None };
        }
        let s = start();
        let mut entries = self.lock();
        if entries.len() >= max {
            drop(entries);
            self.untracked.fetch_add(1, Ordering::Relaxed);
            return Running { tracked: None };
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        entries.insert(
            id,
            Entry {
                started: Instant::now(),
                at_millis: s.at_millis,
                indices: s.indices,
                tenant: s.tenant,
                opaque_id: s.opaque_id,
                trace_id: s.trace_id,
                body: String::new(),
                tally: s.tally,
                msearch: s.msearch,
                owner: s.owner,
                control: s.control,
                peer: s.peer,
                cancelled_at: None,
                disconnected: false,
            },
        );
        drop(entries);
        NOTE.with(|n| *n.borrow_mut() = Some((Arc::clone(self), id)));
        Running {
            tracked: Some((Arc::clone(self), id)),
        }
    }

    /// How many searches the sweep cancelled because their client went.
    #[must_use]
    pub fn disconnected(&self) -> u64 {
        self.disconnected.load(Ordering::Relaxed)
    }

    /// How many searches were not tracked because the table was full.
    #[must_use]
    pub fn untracked(&self) -> u64 {
        self.untracked.load(Ordering::Relaxed)
    }

    /// How many searches are in the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no search is in the table.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The body of `{"live_queries":[..]}`: the searches that match `filter`,
    /// longest running first, at most `size`.
    pub fn body(&self, node_id: &str, filter: &Filter<'_>, size: usize) -> Vec<u8> {
        let now = Instant::now();
        // Only the key of each match is collected under the lock; the text of
        // the few kept is built after, from a second short look.
        let mut keys: Vec<(u64, u64)> = {
            let entries = self.lock();
            entries
                .iter()
                .filter(|(_, e)| {
                    filter.tenant.is_none_or(|t| e.tenant == t)
                        && filter.opaque_id.is_none_or(|o| e.opaque_id == o)
                        && filter.trace_id.is_none_or(|t| e.trace_id == t)
                })
                .map(|(id, e)| (nanos(now.saturating_duration_since(e.started)), *id))
                .collect() // ALLOC: sixteen bytes a match, bounded by the table.
        };
        keys.sort_by_key(|(running, id)| (std::cmp::Reverse(*running), *id));
        keys.truncate(size);
        let rows: Vec<String> = {
            let entries = self.lock();
            keys.iter()
                .filter_map(|(running, id)| {
                    let e = entries.get(id)?; // gone since the first look
                    Some(entry_json(node_id, *id, e, *running))
                })
                .collect() // ALLOC: at most `size` entries.
        };
        let mut out = Vec::from(&b"{\"live_queries\":["[..]);
        for (i, json) in rows.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(json.as_bytes());
        }
        out.extend_from_slice(
            format!(
                "],\"x_serverless_untracked\":{},\"x_serverless_disconnected\":{}}}",
                self.untracked(),
                self.disconnected()
            )
            .as_bytes(),
        );
        out
    }
}

fn nanos(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

fn entry_json(node_id: &str, id: u64, e: &Entry, running: u64) -> String {
    let mut out: Vec<u8> = Vec::new(); // ALLOC: one entry, bounded by its cuts.
    let tally = e.tally.as_deref();
    let (phase, source) = tally.map_or(("coordinating", "unmeasured"), |t| {
        (
            if t.coordinate_nanos().is_some() {
                "shards_or_merge"
            } else {
                "coordinating"
            },
            t.source_label(),
        )
    });
    let get = |op| tally.map_or(0, |t| t.requests(op));
    // A write to a Vec cannot fail.
    let _ = (|| -> std::io::Result<()> {
        use std::io::Write;
        write!(out, "{{\"id\":")?;
        write_json_str(&mut out, &format!("{node_id}:{id}"))?;
        write!(out, ",\"node_id\":")?;
        write_json_str(&mut out, node_id)?;
        write!(out, ",\"timestamp\":{},\"indices\":[", e.at_millis)?;
        for (i, name) in e.indices.split(',').filter(|n| !n.is_empty()).enumerate() {
            if i > 0 {
                out.push(b',');
            }
            write_json_str(&mut out, name)?;
        }
        write!(out, "],\"source\":")?;
        write_json_str(&mut out, &e.body)?;
        write!(out, ",\"labels\":{{\"X-Opaque-Id\":")?;
        write_json_str(&mut out, &e.opaque_id)?;
        write!(
            out,
            "}},\"x_serverless\":{{\"running_time_in_nanos\":{running},\"phase\":\"{phase}\",\
             \"source\":\"{source}\",\"tenant\":"
        )?;
        write_json_str(&mut out, &e.tenant)?;
        write!(out, ",\"trace_id\":")?;
        write_json_str(&mut out, &e.trace_id)?;
        write!(
            out,
            ",\"store\":{{\"time_in_nanos\":{},\"get\":{},\"get_range\":{},\"head\":{},\
             \"bytes_read\":{}}}}}}}",
            tally.map_or(0, |t| t.part_nanos(Part::Store)),
            get(S3Op::Get),
            get(S3Op::GetRange),
            get(S3Op::Head),
            tally.map_or(0, RequestCost::bytes_read),
        )
    })();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
#[path = "insights_live_tests.rs"]
mod tests;
