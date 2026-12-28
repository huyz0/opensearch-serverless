//! The route cluster's health check of the stock cluster (spec
//! `docs/specs/unlisted-indices`): one route node, the rendezvous
//! owner among the live ones, reads the stock cluster's indices once a
//! `serverless.stock.health_check_seconds`, compares them with this
//! cluster's catalog (`pass`) and keeps what it found in the register
//! `<base>unlisted-health`, written only when the warnings change. Every
//! route node shows that register in `_cluster/health` as
//! `serverless_warnings`, read when health is asked and kept for a period.
//!
//! A check costs the stock cluster one metadata request and this cluster
//! a catalog read per name not yet settled: the stock cluster's new
//! indices and the names warned of. No list, no timer per index, and a
//! node that does not own the check makes no request until health is
//! asked.

pub(crate) mod java_names;
pub(crate) mod pass;
pub(crate) mod report;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, SwapOutcome};
use oss_cluster::placement::{ShardKey, owner};
use oss_mem::MemoryBudget;

use super::misses::{Catalog, Found as Held};
use super::release::record;
use super::{Registers, Upstream};
use pass::{Look, Settled};
use report::{Kind, Report};

/// The key the owner of the check is placed by.
const OWNER_KEY: &str = "serverless-unlisted-health";
/// The register's name under the cluster's base.
const REGISTER: &str = "unlisted-health";
/// The most bytes the register holds.
const REGISTER_BYTES: usize = 64 << 10;
/// How often the owner's thread looks whether a check is due.
pub(crate) const TICK: Duration = Duration::from_secs(15);
/// The least a route node keeps the register it read for health.
const LEAST_KEPT: Duration = Duration::from_secs(30);
/// Checks in a row that could not read the stock cluster before health says so.
const FAILS_SHOWN: u32 = 2;

/// What the owner keeps between its checks.
#[derive(Default)]
struct Owning {
    settled: Settled,
    last: Option<Instant>,
    fails: u32,
    /// The register as last read or written, with its generation.
    known: Option<(Option<Report>, u64)>,
}

/// The check and the register's reader of one route node.
pub(crate) struct Watch {
    upstream: Arc<Upstream>,
    store: Arc<dyn BlobStore>,
    base: String,
    node: String,
    look: Box<dyn Look + Send + Sync>,
    agent: ureq::Agent,
    budget: MemoryBudget,
    owning: Mutex<Option<Owning>>,
    /// The register as health last read it, and when.
    shown: Mutex<Option<(Instant, Option<Report>)>>,
}

impl Watch {
    /// The check of node `node`, keeping its register under `base`.
    pub(crate) fn new(
        upstream: &Arc<Upstream>,
        (store, base, node): (&Arc<dyn BlobStore>, &str, &str),
        look: Box<dyn Look + Send + Sync>,
        agent: ureq::Agent,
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
            shown: Mutex::new(None),
        }
    }

    /// One tick of the owner's thread, with `live` the live nodes and
    /// `now_millis` the wall clock: checks when this node owns the check
    /// and a period has passed since its last. Anything else makes no
    /// request.
    pub(crate) fn tick(&self, live: &[&str], now_millis: i64) {
        let period = self.upstream.health_check();
        let mut owning = self.owning.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = owner(ShardKey::new(OWNER_KEY, 0), live.iter().copied()) == Some(&self.node);
        let Some(origin) = self.upstream.origin().filter(|_| mine && !period.is_zero()) else {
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
        let bound = i64::try_from(self.upstream.placeholder_warn().as_millis()).unwrap_or(i64::MAX);
        let checked = java_names::fetch(&self.agent, &origin, &self.budget).and_then(|java| {
            pass::check(&java, &mut state.settled, &*self.look, (now_millis, bound))
        });
        if state.known.is_none() {
            match self.read() {
                Ok(known) => state.known = Some(known),
                Err(why) => {
                    oss_obs::warn!("the unlisted health register could not be read", why = &why);
                    return;
                }
            }
        }
        let before = state
            .known
            .as_ref()
            .and_then(|(r, _)| r.clone())
            .unwrap_or_default();
        let next = match checked {
            Ok(found) => {
                state.fails = 0;
                oss_obs::info!(
                    "unlisted health checked",
                    shadowed = found.shadowed.len(),
                    placeholders = found.placeholders.len(),
                    reads = found.reads,
                    settled = state.settled.len()
                );
                Report {
                    shadowed: Kind::of(found.shadowed),
                    placeholders: Kind::of(found.placeholders),
                    ..Report::default()
                }
            }
            Err(why) => {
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
        match self.write(&next, state.known.as_ref().map_or(0, |(_, g)| *g)) {
            Ok(generation) => {
                state.known = Some((Some(next.clone()), generation));
                *self.shown.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now(), Some(next)));
            }
            Err(why) => {
                // Read again at the next check.
                state.known = None;
                state.last = None;
                oss_obs::warn!("the unlisted health register was not written", why = &why);
            }
        }
    }

    /// The `serverless_warnings` object of `_cluster/health`, or `None`
    /// when no upstream is set, no check runs, or the register warns of
    /// nothing: the register as read at most a period ago.
    pub(crate) fn warnings(&self) -> Option<String> {
        let period = self.upstream.health_check();
        if period.is_zero() || self.upstream.origin().is_none() {
            return None;
        }
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = period.max(LEAST_KEPT);
        if shown.as_ref().is_none_or(|(at, _)| at.elapsed() >= kept) {
            match self.read() {
                Ok((report, _)) => *shown = Some((Instant::now(), report)),
                Err(why) => {
                    oss_obs::warn!("the unlisted health register could not be read", why = &why);
                    let held = shown.as_ref().and_then(|(_, r)| r.clone());
                    *shown = Some((Instant::now(), held));
                }
            }
        }
        shown
            .as_ref()
            .and_then(|(_, r)| r.as_ref())
            .and_then(Report::health)
    }

    fn key(&self) -> String {
        // ALLOC: one key a register call.
        format!("{}{REGISTER}", self.base)
    }

    /// The register and its generation: one GET.
    fn read(&self) -> Result<(Option<Report>, u64), String> {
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

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("base", &self.base)
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

/// What a check reads of this cluster: the catalog's registers and the
/// release records, at most `serverless.stock.catalog_reads_per_second`
/// reads a second.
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

    fn releasing(&self, name: &str) -> Result<bool, String> {
        Ok(record::read(&*self.store, &self.base, name)?.is_some())
    }

    fn pace(&self) {
        let rate = self.upstream.catalog_reads.load(Ordering::Relaxed).max(1);
        std::thread::sleep(Duration::from_micros(
            1_000_000_u64.checked_div(rate).unwrap_or(1_000_000),
        ));
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
