//! The route cluster's health check of the stock cluster (spec
//! `docs/specs/unlisted-indices`): one route node, the rendezvous owner
//! among the live nodes whose lease names the `stock_route` capability,
//! reads the stock cluster's indices once a
//! `serverless.stock.health_check_seconds`, compares them with this
//! cluster's catalog (`pass`) and its release fences and marks with the
//! release records they name (`releases`), and keeps what it found in the register
//! `<base>unlisted-health`, written only when the warnings change. Every
//! route node shows that register in `_cluster/health` as
//! `serverless_warnings`, read when health is asked and kept for a period.
//!
//! A check costs the stock cluster one metadata request and one templates
//! request, and this cluster a catalog read per name not yet settled (the
//! stock cluster's new indices and the names warned of) and a record read
//! per name a release mark or fence names. No list, no timer per index, and a
//! node that does not own the check makes no request until health is
//! asked. A check runs on its own thread, so a long one (a new owner
//! settling every name, paced) never holds up the node's stop.

pub(crate) mod counters;
pub(crate) mod java_fences;
pub(crate) mod java_names;
pub(crate) mod pass;
pub(crate) mod releases;
pub(crate) mod report;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, SwapOutcome};
use oss_cluster::placement::{ShardKey, owner};
use oss_format::NodeLease;
use oss_mem::{MemoryBudget, Pool, Reservation};

use super::misses::{Catalog, Found as Held};
use super::release::record;
use super::{Registers, Upstream};
use counters::{Counters, bump};
use pass::{Look, Settled};
use report::{Kind, Report};

/// The key the owner of the check is placed by.
const OWNER_KEY: &str = "serverless-unlisted-health";
/// The register's name under the cluster's base.
const REGISTER: &str = "unlisted-health";
/// The most bytes the register holds.
const REGISTER_BYTES: usize = 64 << 10;
/// How often a route node looks whether it owns a check that is due.
pub(crate) const TICK: Duration = Duration::from_secs(15);
/// The least a route node keeps the register it read for health.
const LEAST_KEPT: Duration = Duration::from_secs(30);
/// Checks in a row that could not read the stock cluster before health says so.
const FAILS_SHOWN: u32 = 2;
/// What a settled name is reserved at between checks: its name, uuid and
/// the map's entry.
const SETTLED_ENTRY_BYTES: usize = 384;

/// What the owner keeps between its checks.
#[derive(Default)]
struct Owning {
    settled: Settled,
    /// The memory `settled` holds.
    held: Option<Reservation>,
    /// What the last check found shadowed, and the fences and marks it
    /// found left behind: each is shown once two checks in a row found
    /// it, so a release that ends between a check's two reads of a name
    /// (Java's answer, then the record) is not shown.
    suspects: [BTreeSet<String>; 3],
    last: Option<Instant>,
    fails: u32,
    /// The register as last read or written, with its generation.
    known: Option<(Option<Report>, u64)>,
}

/// What health last read of the register.
#[derive(Default)]
struct Shown {
    at: Option<Instant>,
    report: Option<Report>,
    /// A request is reading the register now; others show what is kept.
    reading: bool,
}

/// The check and the register's reader of one route node.
pub(crate) struct Watch {
    upstream: Arc<Upstream>,
    store: Arc<dyn BlobStore>,
    base: String,
    node: String,
    look: Box<dyn Look + Send + Sync>,
    agent: super::identity::Own,
    budget: MemoryBudget,
    owning: Mutex<Option<Owning>>,
    /// A check's thread is running.
    running: AtomicBool,
    shown: Mutex<Shown>,
    counters: Counters,
}

impl Watch {
    /// The check of node `node`, keeping its register under `base`.
    pub(crate) fn new(
        upstream: &Arc<Upstream>,
        (store, base, node): (&Arc<dyn BlobStore>, &str, &str),
        look: Box<dyn Look + Send + Sync>,
        agent: super::identity::Own,
        budget: MemoryBudget,
    ) -> Self {
        Self {
            upstream: Arc::clone(upstream),
            store: Arc::clone(store),
            base: base.to_owned(),
            node: node.to_owned(),
            look,
            agent,
            budget,
            owning: Mutex::new(None),
            running: AtomicBool::new(false),
            shown: Mutex::default(),
            counters: Counters::default(),
        }
    }

    /// Starts [`Watch::tick`] on a thread of its own unless one runs.
    pub(crate) fn tick_apart(self: &Arc<Self>, leases: Arc<[NodeLease]>, now_millis: i64) {
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let watch = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name("stock-health-check".to_owned())
            .spawn(move || {
                watch.tick(&leases, now_millis);
                watch.running.store(false, Ordering::Release);
            });
        if let Err(e) = started {
            self.running.store(false, Ordering::Release);
            oss_obs::warn!(
                "the unlisted health check did not start",
                why = &e.to_string()
            );
        }
    }

    /// The live nodes that may own the check: unrevoked, unexpired, and
    /// naming the `stock_route` capability.
    fn candidates(leases: &[NodeLease], now_millis: i64) -> Vec<&str> {
        // ALLOC: one id a live node, once a tick.
        leases
            .iter()
            .filter(|l| !l.revoked && l.caps.stock_route && !l.is_expired_at(now_millis))
            .map(|l| l.node_id.as_str())
            .collect()
    }

    /// One tick over the live nodes' `leases` at `now_millis` on the wall
    /// clock: checks when this node owns the check and a period has passed
    /// since its last. Anything else makes no request.
    pub(crate) fn tick(&self, leases: &[NodeLease], now_millis: i64) {
        let period = self.upstream.health_check();
        let mut owning = self.owning.lock().unwrap_or_else(PoisonError::into_inner);
        let live = Self::candidates(leases, now_millis);
        let mine = owner(ShardKey::new(OWNER_KEY, 0), live.iter().copied()) == Some(&self.node);
        let origin = self.upstream.origin().filter(|_| mine && !period.is_zero());
        self.counters
            .owning
            .store(origin.is_some(), Ordering::Relaxed);
        let Some(origin) = origin else {
            // A node that stops owning forgets what it settled: a later
            // owner settles every name again.
            *owning = None;
            return;
        };
        let state = owning.get_or_insert_with(Owning::default);
        if state.last.is_some_and(|at| at.elapsed() < period) {
            return;
        }
        state.last = Some(Instant::now());
        bump(&self.counters.checks);
        self.counters
            .last_check_millis
            .store(now_millis, Ordering::Relaxed);
        if state.known.is_none() {
            match self.read() {
                Ok(known) => state.known = Some(known),
                Err(why) => {
                    bump(&self.counters.failed);
                    oss_obs::warn!("the unlisted health register could not be read", why = &why);
                    return;
                }
            }
        }
        let bound = i64::try_from(self.upstream.placeholder_warn().as_millis()).unwrap_or(i64::MAX);
        bump(&self.counters.stock_requests);
        let checked =
            java_names::fetch(&self.agent, &origin, &self.budget).and_then(|(java, _held)| {
                let mut found =
                    pass::check(&java, &mut state.settled, &*self.look, (now_millis, bound))?;
                // Read after the pass, so its memory is held only while
                // judged and a release that ends meanwhile is seen ended.
                bump(&self.counters.stock_requests);
                let (fences, _fenced) = java_fences::fetch(&self.agent, &origin, &self.budget)?;
                let read = std::mem::take(&mut found.records);
                let releases = releases::check(&java, &fences, (&*self.look, read), now_millis)?;
                Ok((found, releases))
            });
        let before = state
            .known
            .as_ref()
            .and_then(|(r, _)| r.clone())
            .unwrap_or_default();
        let next = match checked {
            Ok((found, releases)) => {
                state.fails = 0;
                let reads = found.reads.saturating_add(releases.reads);
                self.counters
                    .record_reads
                    .fetch_add(reads, Ordering::Relaxed);
                self.hold_settled(state);
                oss_obs::info!(
                    "unlisted health checked",
                    shadowed = found.shadowed.len(),
                    placeholders = found.placeholders.len(),
                    stuck = releases.stuck.len(),
                    fences = releases.fences.len(),
                    marks = releases.marks.len(),
                    reads = reads,
                    settled = state.settled.len()
                );
                let [shadowed, fences, marks] = &mut state.suspects;
                Report {
                    shadowed: Kind::of(twice(shadowed, found.shadowed)),
                    placeholders: Kind::of(found.placeholders),
                    stuck: Kind::of(releases.stuck),
                    fences: Kind::of(twice(fences, releases.fences)),
                    marks: Kind::of(twice(marks, releases.marks)),
                    pipelines: if self
                        .upstream
                        .forward_default_pipeline
                        .load(Ordering::Relaxed)
                    {
                        Kind::of(found.pipelines)
                    } else {
                        Kind::default()
                    },
                    ..Report::default()
                }
            }
            Err(why) => {
                bump(&self.counters.failed);
                state.fails = state.fails.saturating_add(1);
                oss_obs::warn!(
                    "the unlisted health check failed",
                    why = &why,
                    fails = state.fails
                );
                if state.fails < FAILS_SHOWN {
                    return;
                }
                Report {
                    failed: Some(why),
                    ..before.clone()
                }
            }
        };
        if next.same_warnings(&before) {
            return;
        }
        let next = Report {
            owner: self.node.clone(),
            changed_millis: now_millis,
            ..next
        };
        bump(&self.counters.register_writes);
        match self.write(&next, state.known.as_ref().map_or(0, |(_, g)| *g)) {
            Ok(generation) => {
                state.known = Some((Some(next.clone()), generation));
                let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
                shown.at = Some(Instant::now());
                shown.report = Some(next);
            }
            Err(why) => {
                // Read again at the next check, a period on.
                state.known = None;
                oss_obs::warn!("the unlisted health register was not written", why = &why);
            }
        }
    }

    /// Reserves what the settled names hold; forgets them, to be read
    /// again at the next check, when the pool cannot hold them.
    fn hold_settled(&self, state: &mut Owning) {
        state.held = None;
        let bytes = state.settled.len().saturating_mul(SETTLED_ENTRY_BYTES);
        match self.budget.try_reserve(Pool::RequestBodies, bytes) {
            Ok(held) => state.held = Some(held),
            Err(e) => {
                oss_obs::warn!(
                    "the unlisted health check forgets what it settled",
                    why = &e.to_string()
                );
                state.settled = Settled::default();
            }
        }
    }

    /// The `serverless_warnings` object of `_cluster/health`, or `None`
    /// when no upstream is set, no check runs, or the register warns of
    /// nothing: the register as read at most a period ago. One request
    /// reads it while the others show what is kept.
    pub(crate) fn warnings(&self) -> Option<String> {
        let period = self.upstream.health_check();
        if period.is_zero() || self.upstream.origin().is_none() {
            return None;
        }
        let kept = period.max(LEAST_KEPT);
        {
            let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
            let fresh = shown.at.is_some_and(|at| at.elapsed() < kept);
            if fresh || shown.reading {
                return shown.report.as_ref().and_then(Report::health);
            }
            shown.reading = true;
        }
        let read = self.read();
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.reading = false;
        shown.at = Some(Instant::now());
        match read {
            Ok((report, _)) => shown.report = report,
            Err(why) => {
                oss_obs::warn!("the unlisted health register could not be read", why = &why);
            }
        }
        shown.report.as_ref().and_then(Report::health)
    }

    fn key(&self) -> String {
        // ALLOC: one key a register call.
        format!("{}{REGISTER}", self.base)
    }

    /// The `serverless_unlisted` object of `_nodes/stats`, or `None` when no
    /// upstream is set or the check is off.
    pub(crate) fn stats(&self) -> Option<String> {
        self.upstream.origin()?;
        if self.upstream.health_check().is_zero() {
            return None;
        }
        Some(self.counters.json())
    }

    /// The register and its generation: one GET.
    fn read(&self) -> Result<(Option<Report>, u64), String> {
        bump(&self.counters.register_reads);
        // ALLOC: one buffer a read, REGISTER_BYTES.
        let mut buf = vec![0_u8; REGISTER_BYTES];
        match self.store.read_register(&self.key(), &mut buf) {
            Ok(Some(read)) => {
                let text = buf.get(..read.len).unwrap_or_default();
                Ok((Some(Report::parse(text)?), read.generation))
            }
            Ok(None) => Ok((None, 0)),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Writes `report` over the register at `generation` (0: absent): one
    /// conditional PUT. Two owners at once write in turn, each over what it
    /// read.
    fn write(&self, report: &Report, generation: u64) -> Result<u64, String> {
        let text = report.to_json();
        if text.len() > REGISTER_BYTES {
            return Err(format!("a health report past {REGISTER_BYTES} bytes"));
        }
        let outcome = if generation == 0 {
            self.store.create_register(&self.key(), text.as_bytes())
        } else {
            self.store
                .swap_register(&self.key(), generation, text.as_bytes())
        };
        match outcome.map_err(|e| e.to_string())? {
            SwapOutcome::Applied(generation) => Ok(generation),
            SwapOutcome::Conflict(_) => Err("another node wrote the register first".to_owned()),
        }
    }
}

/// The names of `seen` the last check found too; `suspects` becomes `seen`.
fn twice(suspects: &mut BTreeSet<String>, seen: Vec<String>) -> Vec<String> {
    let seen: BTreeSet<String> = seen.into_iter().collect();
    // ALLOC: the names two checks in a row found.
    let shown = seen.intersection(suspects).cloned().collect();
    *suspects = seen;
    shown
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("base", &self.base)
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

/// What a check reads of this cluster: the catalog's registers and the
/// release records, at half `serverless.stock.catalog_reads_per_second`,
/// beside the requests' own reads.
pub(super) struct CatalogLook {
    pub(super) catalog: Registers,
    pub(super) store: Arc<dyn BlobStore>,
    pub(super) base: String,
    pub(super) upstream: Arc<Upstream>,
}

impl Look for CatalogLook {
    fn held(&self, name: &str) -> Result<bool, String> {
        Ok(self.catalog.find(name)? == Held::Present)
    }

    fn release(&self, name: &str) -> Result<Option<releases::Release>, String> {
        Ok(
            record::read(&*self.store, &self.base, name)?.map(|r| releases::Release {
                expires_millis: i64::try_from(r.expires_millis).unwrap_or(i64::MAX),
                stuck: r.stuck.is_some(),
                id: r.id,
                uuid: r.uuid,
            }),
        )
    }

    fn pace(&self) {
        let rate = self
            .upstream
            .catalog_reads
            .load(Ordering::Relaxed)
            .checked_div(2)
            .unwrap_or(1)
            .max(1);
        std::thread::sleep(Duration::from_micros(
            1_000_000_u64.checked_div(rate).unwrap_or(1_000_000),
        ));
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
