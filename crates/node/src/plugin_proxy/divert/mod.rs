//! A route node of an unlisted-index cluster: a read that names only
//! indices this cluster does not hold, and a write to one the stock cluster
//! holds, go to the stock cluster's HTTP, as sent, and the answer comes
//! back unchanged (ADR 0218 section 9; spec `docs/specs/unlisted-indices`).
//!
//! The decision is the router's divert ([`oss_rest::Divert`]): taken before
//! the guard and the content checks, from the method and the path alone,
//! so the body stays unread and Java judges the credentials. Which reads
//! are candidates is `names`; whether the catalog holds a name is
//! `misses`, kept and confirmed by the change stripes; whether Java holds
//! a written name is `holds`. A name whose state cannot be read is
//! refused, never placed on a guess. With
//! `serverless.stock.upstream` unset nothing is looked up, nothing is sent,
//! and a create records nothing more in its stripe.

mod ask;
mod bulk_scan;
pub(crate) mod creates;
mod forward;
pub(crate) mod holds;
pub(crate) mod misses;
pub(crate) mod names;
pub mod release;
pub(crate) mod setting;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use oss_meta::{ChangeStripes, DescriptorStore, Snapshot, Target};
use oss_rest::{Diverting, Exception, Request, Response, RestError, Router};
use oss_types::settings::Source;

use super::relay;
use ask::{ASK_TIMEOUT, HeadOfName};
use forward::Forward;
use holds::{Holds, Place};
use misses::{Catalog, Found, Misses, Unread};

/// The wait for a connect to the stock cluster.
const CONNECT: Duration = Duration::from_secs(3);
/// The wait for its answer's head and each read after.
const TIMEOUT: Duration = Duration::from_secs(300);
/// The register bytes read to tell a name absent: a larger register is
/// present, which is all a lookup needs.
const FIND_BYTES: usize = 4 << 10;

/// The stock cluster's origin, as the cluster settings say now.
#[derive(Debug)]
pub struct Upstream {
    origin: RwLock<Option<Arc<str>>>,
    /// Whether an origin is set: also whether creates are recorded in their
    /// stripes.
    on: Arc<AtomicBool>,
    max_forwards: AtomicUsize,
    catalog_reads: Arc<AtomicU64>,
    /// Counts origin changes, so an answer kept from one origin is not
    /// taken for another's.
    generation: AtomicU64,
    /// Java's answers, shared by the divert and the create check once the
    /// divert is mounted.
    holds: OnceLock<Arc<Holds>>,
    /// How long a look at the stock cluster's plugins is trusted.
    security_check: AtomicU64,
    /// Seconds a forwarded write's body may be sent for.
    forward_write: AtomicU64,
    /// The stock members' base path, when one is set.
    stock_base: RwLock<Option<Arc<str>>>,
    /// Seconds a release's runner claims it for.
    release_claim: AtomicU64,
    /// Seconds a release holds its fence after Java's delete.
    fence_hold: AtomicU64,
}

impl Default for Upstream {
    fn default() -> Self {
        let reads = setting::CATALOG_READS.default();
        Self {
            origin: RwLock::new(None),
            on: Arc::new(AtomicBool::new(false)),
            max_forwards: AtomicUsize::new(
                usize::try_from(setting::MAX_FORWARDS.default()).unwrap_or(1),
            ),
            catalog_reads: Arc::new(AtomicU64::new(u64::try_from(reads).unwrap_or(1))),
            generation: AtomicU64::new(0),
            holds: OnceLock::new(),
            security_check: AtomicU64::new(
                u64::try_from(setting::SECURITY_CHECK.default()).unwrap_or(300),
            ),
            forward_write: AtomicU64::new(
                u64::try_from(setting::FORWARD_WRITE.default()).unwrap_or(300),
            ),
            stock_base: RwLock::new(None),
            release_claim: AtomicU64::new(
                u64::try_from(setting::RELEASE_CLAIM.default()).unwrap_or(300),
            ),
            fence_hold: AtomicU64::new(
                u64::try_from(setting::FENCE_HOLD.default()).unwrap_or(1_800),
            ),
        }
    }
}

impl Upstream {
    /// Takes the `serverless.stock.*` settings from `held`. An origin that is not one is logged and leaves the
    /// node sending nothing.
    pub fn apply(&self, held: &dyn Source) {
        let origin = match parse_origin(setting::UPSTREAM.get(held)) {
            Ok(origin) => origin,
            Err(why) => {
                oss_obs::warn!(
                    "serverless.stock.upstream refused, nothing is sent to the stock cluster",
                    why = &why
                );
                None
            }
        };
        if let Ok(n) = setting::CATALOG_READS.get(held) {
            self.catalog_reads
                .store(u64::try_from(n).unwrap_or(1), Ordering::Relaxed);
        }
        if let Ok(n) = setting::SECURITY_CHECK.get(held) {
            self.security_check
                .store(u64::try_from(n).unwrap_or(300), Ordering::Relaxed);
        }
        if let Ok(n) = setting::RELEASE_CLAIM.get(held) {
            self.release_claim
                .store(u64::try_from(n).unwrap_or(300), Ordering::Relaxed);
        }
        if let Ok(n) = setting::FENCE_HOLD.get(held) {
            self.fence_hold
                .store(u64::try_from(n).unwrap_or(1_800), Ordering::Relaxed);
        }
        if let Ok(n) = setting::FORWARD_WRITE.get(held) {
            self.forward_write
                .store(u64::try_from(n).unwrap_or(300), Ordering::Relaxed);
        }
        let base = match stock_base_of(setting::STOCK_BASE.get(held)) {
            Ok(base) => base,
            Err(why) => {
                oss_obs::warn!(
                    "serverless.stock.base refused, no index is released",
                    why = why
                );
                None
            }
        };
        // ALLOC: one base a settings change.
        let base = base.map(Arc::from);
        *self
            .stock_base
            .write()
            .unwrap_or_else(PoisonError::into_inner) = base;
        if let Ok(n) = setting::MAX_FORWARDS.get(held) {
            self.max_forwards
                .store(usize::try_from(n).unwrap_or(1), Ordering::Relaxed);
        }
        let mut slot = self.origin.write().unwrap_or_else(PoisonError::into_inner);
        if slot.as_deref() != origin.as_deref() {
            oss_obs::info!(
                "stock upstream changed",
                upstream = origin.as_deref().unwrap_or("")
            );
            // ALLOC: one origin a change of the setting.
            *slot = origin.map(Arc::from);
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        self.on.store(slot.is_some(), Ordering::Relaxed);
    }

    /// The stock members' base path, when one is set.
    pub fn stock_base(&self) -> Option<Arc<str>> {
        self.stock_base
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How long a release's runner claims it for
    /// (`serverless.stock.release_claim_seconds`).
    pub(crate) fn release_claim(&self) -> Duration {
        Duration::from_secs(self.release_claim.load(Ordering::Relaxed))
    }

    /// How long a release holds its fence after Java's delete
    /// (`serverless.stock.release_fence_hold_seconds`).
    pub(crate) fn release_fence_hold(&self) -> Duration {
        Duration::from_secs(self.fence_hold.load(Ordering::Relaxed))
    }

    /// Whether the stock cluster runs the security plugin, as the divert
    /// last looked, looking again when that look is too old.
    ///
    /// # Errors
    ///
    /// The divert not mounted, or Java not saying.
    pub(crate) fn secured(&self) -> Result<bool, String> {
        let holds = self
            .holds
            .get()
            .ok_or("the divert to the stock cluster is not mounted")?;
        let origin = self.generation.load(Ordering::Acquire);
        let period = Duration::from_secs(self.security_check.load(Ordering::Relaxed));
        holds.secured(origin, period).ok_or_else(|| {
            "the stock cluster did not say whether it runs the security plugin".to_owned()
        })
    }

    /// The origin, when one is set.
    fn origin(&self) -> Option<Arc<str>> {
        if !self.on.load(Ordering::Relaxed) {
            return None;
        }
        self.origin
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How long a forwarded write's body may be sent for
    /// (`serverless.stock.forward_write_seconds`).
    pub(crate) fn forward_write(&self) -> Duration {
        Duration::from_secs(self.forward_write.load(Ordering::Relaxed))
    }

    /// The flag that says an origin is set, for a catalog that records
    /// creates in their stripes only then.
    pub(crate) fn switch(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.on)
    }
}

/// The stock base `text` names: `None` when empty; refused unless it ends
/// in `/` and every segment before is a plain name (not empty, `.` or `..`).
fn stock_base_of(text: &str) -> Result<Option<&str>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let Some(path) = text.strip_suffix('/') else {
        return Err("a base path ends in /");
    };
    if path
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err("a base path's segments are names, not empty, . or ..");
    }
    Ok(Some(text))
}

/// `text` as an origin: `http` or `https`, a host, an optional port, and
/// nothing else. Empty is none.
///
/// # Errors
///
/// A value that is not such an origin, named.
pub(crate) fn parse_origin(text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let rest = text
        .strip_prefix("http://")
        .or_else(|| text.strip_prefix("https://"))
        .ok_or_else(|| format!("[{text}] is not an http or https origin"))?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    let bad = |c: char| matches!(c, '/' | '@' | '?' | '#') || c.is_whitespace() || c.is_control();
    if authority.is_empty() || authority.contains(bad) {
        return Err(format!(
            "[{text}] must be scheme, host and port only: no path, user or query"
        ));
    }
    let origin = text.strip_suffix('/').unwrap_or(text);
    Ok(Some(origin.to_owned()))
}

/// The catalog a route node reads: its descriptors and their stripes.
struct Registers {
    descriptors: DescriptorStore,
    stripes: ChangeStripes,
}

impl Catalog for Registers {
    fn find(&self, name: &str) -> Result<Found, String> {
        let mut buf = [0u8; FIND_BYTES];
        match self.descriptors.resolve_raw(name, &mut buf) {
            Ok(found) if found.target == Target::Absent => Ok(Found::Absent),
            Ok(_) => Ok(Found::Present),
            // A register too large for the buffer holds something; a name
            // the rules refuse is served here, which refuses it.
            Err(e) if e.is_short_buffer() => Ok(Found::Present),
            Err(oss_meta::MetaError::InvalidName(_)) => Ok(Found::Present),
            Err(e) => Err(e.to_string()),
        }
    }

    fn stripe(&self, stripe: usize) -> Result<Snapshot, String> {
        self.stripes.read(stripe).map_err(|e| e.to_string())
    }
}

/// The divert: reads naming only names the catalog does not hold, and
/// writes to a name the catalog does not hold and Java does.
struct Unheld {
    upstream: Arc<Upstream>,
    misses: Misses,
    holds: Arc<Holds>,
}

impl oss_rest::Divert for Unheld {
    fn diverts(&self, req: &Diverting<'_>) -> Result<bool, RestError> {
        if !self.upstream.on.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if let Some(names) = names::named(req.method(), req.path()) {
            let (mut here, mut there) = (None, None);
            for name in &names {
                match self.misses.look(name).map_err(unread)? {
                    Found::Present => here = here.or(Some(name)),
                    Found::Absent => there = there.or(Some(name)),
                }
            }
            return match (here, there) {
                (Some(here), Some(there)) => Err(mixed(here, there)),
                (None, _) => Ok(true),
                (Some(_), None) => Ok(false),
            };
        }
        let Some(name) = names::written(req.method(), req.path()) else {
            return Ok(false);
        };
        if self.misses.look(&name).map_err(unread)? == Found::Present {
            return Ok(false);
        }
        let origin = self.upstream.generation.load(Ordering::Acquire);
        let most = self.upstream.max_forwards.load(Ordering::Relaxed);
        match self
            .holds
            .place(&name, req.header("authorization"), origin, most)
        {
            Place::There => Ok(true),
            Place::Here => Ok(false),
            // ALLOC: error path; one message.
            Place::Denied(status) => Err(RestError::exception(
                status,
                Exception::new(
                    "security_exception",
                    format!(
                        "the stock cluster answered [{status}] when asked whether it holds [{name}]; the write is not placed"
                    ),
                ),
            )),
            Place::Unknown => Err(unavailable(
                "the stock cluster did not say whether it holds the written name; retry",
            )),
            Place::Busy => Err(RestError::exception(
                429,
                Exception::new(
                    "rejected_execution_exception",
                    "more names are being asked of the stock cluster than serverless.stock.max_forwards allows",
                ),
            )),
        }
    }
}

/// What a read naming one name of each home answers: neither home can
/// serve it whole.
fn mixed(here: &str, there: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        400,
        Exception::new(
            "illegal_argument_exception",
            format!(
                "[{here}] is a serverless index and [{there}] is not; a request names the indices of one home: send one request to each"
            ),
        ),
    )
}

/// What a name whose state is not known answers.
fn unread(why: Unread) -> RestError {
    match why {
        Unread::Budget => RestError::exception(
            429,
            Exception::new(
                "rejected_execution_exception",
                "more names were looked up this second than serverless.stock.catalog_reads_per_second allows",
            ),
        ),
        Unread::Failed => unavailable("the catalog could not be read to place the request"),
    }
}

pub(super) fn unavailable(why: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        503,
        Exception::new("stock_forward_unavailable_exception", why.to_owned()),
    )
}

/// `router` with the divert: reads of names `descriptors` does not hold,
/// and writes to such a name the stock cluster holds,
/// confirmed through `stripes` once a `window`, go to the stock cluster
/// `upstream` names, a body of at most `max_body` bytes.
pub(crate) fn mount(
    router: Router,
    upstream: &Arc<Upstream>,
    (descriptors, stripes): (DescriptorStore, ChangeStripes),
    window: Duration,
    max_body: u64,
) -> Router {
    let catalog = Registers {
        descriptors,
        stripes,
    };
    let ask = HeadOfName {
        upstream: Arc::clone(upstream),
        agent: relay::agent(CONNECT, ASK_TIMEOUT),
    };
    let unheld = Unheld {
        upstream: Arc::clone(upstream),
        // ALLOC: once a node.
        misses: Misses::new(Box::new(catalog), window, Box::new(std::time::Instant::now))
            .with_reads_per_second(Arc::clone(&upstream.catalog_reads)),
        holds: Arc::clone(upstream.holds.get_or_init(|| {
            // ALLOC: once a node.
            Arc::new(Holds::new(
                Box::new(ask),
                window,
                Box::new(std::time::Instant::now),
            ))
        })),
    };
    let forward = Forward {
        upstream: Arc::clone(upstream),
        agent: relay::agent(CONNECT, TIMEOUT),
        in_flight: AtomicUsize::new(0),
        max_body,
    };
    router.with_divert(
        Arc::new(unheld),
        move |req: &mut Request<'_>, resp: &mut Response<'_>| forward.handle(req, resp),
    )
}

/// [`mount`] over the node's own catalog, confirmed as its index cache
/// confirms, with the HTTP edge's body bound, and the release routes over
/// `indices`, reserving from `budget`.
///
/// # Errors
///
/// The catalog's base cannot prefix a key, a route already registered, or
/// no process nonce drawn.
pub(crate) fn assembled(
    router: Router,
    store: &Arc<dyn oss_blob::BlobStore>,
    config: &crate::assemble::Config,
    (indices, settings, deletes, budget): (
        &Arc<crate::index_route::IndexService>,
        &Arc<crate::settings_route::SettingsService>,
        &Arc<crate::index_delete::DeleteService>,
        &oss_mem::MemoryBudget,
    ),
) -> Result<Router, crate::assemble::AssembleError> {
    let store_error = |e: oss_meta::MetaError| crate::assemble::AssembleError::Store(e.to_string());
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(store_error)?;
    let stripes = config
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(store_error)?;
    let router = mount(
        router,
        &config.live.stock_upstream,
        (descriptors, stripes),
        Duration::from_millis(config.index_confirm_millis),
        oss_rest::ServerConfig::default().max_content_length,
    );
    release::route::mount(
        router,
        &config.live.stock_upstream,
        (store, &config.base),
        (indices, settings, deletes),
        (
            &config.node_id,
            budget,
            Duration::from_millis(config.index_confirm_millis),
        ),
    )
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
