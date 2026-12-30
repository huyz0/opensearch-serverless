//! The stock cluster's origin and the `serverless.stock.*` settings a route
//! node holds, as the cluster settings say now.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use oss_types::settings::Source;

use super::holds::Holds;
use super::setting;

/// The stock cluster's origin, as the cluster settings say now.
#[derive(Debug)]
pub struct Upstream {
    pub(super) origin: RwLock<Option<Arc<str>>>,
    /// Whether an origin is set: also whether creates are recorded in their
    /// stripes.
    pub(super) on: Arc<AtomicBool>,
    pub(super) max_forwards: AtomicUsize,
    pub(super) catalog_reads: Arc<AtomicU64>,
    /// Counts origin changes, so an answer kept from one origin is not
    /// taken for another's.
    pub(super) generation: AtomicU64,
    /// Java's answers, shared by the divert and the create check once the
    /// divert is mounted.
    pub(super) holds: OnceLock<Arc<Holds>>,
    /// How long a look at the stock cluster's plugins is trusted.
    pub(super) security_check: AtomicU64,
    /// Seconds a forwarded write's body may be sent for.
    pub(super) forward_write: AtomicU64,
    /// The stock members' base path, when one is set.
    pub(super) stock_base: RwLock<Option<Arc<str>>>,
    /// Seconds a release's runner claims it for.
    pub(super) release_claim: AtomicU64,
    /// Seconds a release holds its fence after Java's delete.
    pub(super) fence_hold: AtomicU64,
    /// The health check of the stock cluster, once the divert is mounted.
    pub(super) watch: OnceLock<Arc<super::watch::Watch>>,
    /// Seconds between health checks of the stock cluster's names; 0 none.
    pub(super) health_check: AtomicU64,
    /// Seconds a listed hybrid index may live before health warns of it.
    pub(super) placeholder_warn: AtomicU64,
    /// Whether a write to a stock index with a default pipeline is
    /// forwarded.
    pub(super) forward_default_pipeline: AtomicBool,
    /// The trust and the route node's own identity toward the stock
    /// cluster, from node-local files, once the divert is assembled.
    pub(super) identity: OnceLock<Arc<super::identity::Identity>>,
    /// Whether this node authenticates and authorizes every request.
    pub(super) guarded: AtomicBool,
    /// Whether this node takes its security configuration from the stock
    /// cluster's mirror (`serverless.security.source: stock`).
    pub(super) mirrored: AtomicBool,
    /// The stock cluster the mirror is pinned to
    /// (`serverless.security.stock_cluster_uuid`), when set.
    pub(super) pinned: RwLock<Option<Arc<str>>>,
    /// The last reason logged for not serving beside the security plugin,
    /// with its origin generation: each is logged once, not each request.
    logged: Mutex<Option<(u64, &'static str)>>,
}

impl crate::plugin_gates::StockWatch for Upstream {
    fn warnings(&self) -> Option<String> {
        self.watch.get()?.warnings()
    }

    fn stats(&self) -> Option<String> {
        self.watch.get()?.stats()
    }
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
            watch: OnceLock::new(),
            health_check: AtomicU64::new(
                u64::try_from(setting::HEALTH_CHECK.default()).unwrap_or(300),
            ),
            placeholder_warn: AtomicU64::new(
                u64::try_from(setting::PLACEHOLDER_WARN.default()).unwrap_or(86_400),
            ),
            forward_default_pipeline: AtomicBool::new(false),
            identity: OnceLock::new(),
            guarded: AtomicBool::new(false),
            mirrored: AtomicBool::new(false),
            pinned: RwLock::new(None),
            logged: Mutex::new(None),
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
        if let Ok(n) = setting::HEALTH_CHECK.get(held) {
            self.health_check
                .store(u64::try_from(n).unwrap_or(300), Ordering::Relaxed);
        }
        if let Ok(n) = setting::PLACEHOLDER_WARN.get(held) {
            self.placeholder_warn
                .store(u64::try_from(n).unwrap_or(86_400), Ordering::Relaxed);
        }
        if let Ok(word) = setting::FORWARD_DEFAULT_PIPELINE.get(held) {
            self.forward_default_pipeline
                .store(word == "allow", Ordering::Relaxed);
        }
        let source = crate::security_setting::mirror::SOURCE;
        self.mirrored.store(
            held.value(source.key()).map(|v| source.parse(v)) == Some(Ok("stock")),
            Ordering::Relaxed,
        );
        let pin = held
            .value(crate::security_setting::mirror::STOCK_CLUSTER_UUID.key())
            .filter(|v| !v.is_empty())
            // ALLOC: one uuid a settings change.
            .map(Arc::from);
        *self.pinned.write().unwrap_or_else(PoisonError::into_inner) = pin;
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

    /// The trust and the route node's own identity toward the stock
    /// cluster: none until the divert is assembled with its files.
    pub(super) fn identity(&self) -> Arc<super::identity::Identity> {
        self.identity
            .get()
            .cloned()
            // ALLOC: once a mount of a divert assembled without files.
            .unwrap_or_else(|| Arc::new(super::identity::Identity::none()))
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

    /// What keeps this node from serving beside a stock cluster running the
    /// security plugin, at origin generation `origin`, if anything (ADR 0218
    /// section 10): it must check every request (its guard on), against the
    /// stock cluster's own configuration (reading the mirror), of the
    /// cluster it sends to (the `cluster_uuid` the route node read at the
    /// last look is the mirror's pin), and ask that cluster as itself, so a
    /// create's check and a release's calls are authorized there.
    pub(crate) fn secured_unserved(&self, origin: u64) -> Option<&'static str> {
        if !self.guarded.load(Ordering::Relaxed) {
            return Some("this node's security is off");
        }
        if !self.mirrored.load(Ordering::Relaxed) {
            return Some("serverless.security.source is not stock");
        }
        let url = self
            .origin
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !url.is_some_and(|o| self.identity().speaks_to(&o)) {
            return Some("the route node has no identity of its own toward the stock cluster");
        }
        let pinned = self
            .pinned
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let read = self.holds.get().and_then(|h| h.cluster_uuid(origin));
        match (pinned, read) {
            (Some(pin), Some(read)) if pin == read => None,
            (_, None) => Some(
                "the stock cluster did not tell the route node its cluster_uuid (GET / needs cluster:monitor/main)",
            ),
            _ => {
                Some("the upstream is not the cluster serverless.security.stock_cluster_uuid pins")
            }
        }
    }

    /// Whether a release is refused for the stock cluster's security plugin:
    /// it runs it ([`Self::secured`]) and this node cannot serve beside it
    /// ([`Self::secured_unserved`]), which is logged.
    ///
    /// # Errors
    ///
    /// As [`Self::secured`].
    pub(crate) fn secured_refused(&self) -> Result<bool, String> {
        let origin = self.generation.load(Ordering::Acquire);
        if !self.secured()? {
            return Ok(false);
        }
        Ok(self.unserved_logged(origin))
    }

    /// Whether [`Self::secured_unserved`] has a reason, logging it: a
    /// client is told only that the node is not set up for it.
    pub(crate) fn unserved_logged(&self, origin: u64) -> bool {
        let Some(missing) = self.secured_unserved(origin) else {
            return false;
        };
        let mut logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        if *logged != Some((origin, missing)) {
            *logged = Some((origin, missing));
            let read = self.holds.get().and_then(|h| h.cluster_uuid(origin));
            oss_obs::warn!(
                "refused beside the stock cluster's security plugin",
                missing = missing,
                cluster_uuid = read.as_deref().unwrap_or("")
            );
        }
        true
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
    pub(super) fn origin(&self) -> Option<Arc<str>> {
        if !self.on.load(Ordering::Relaxed) {
            return None;
        }
        self.origin
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// One tick of the health check over the live nodes' `leases`, on a
    /// thread of its own (see `watch::Watch::tick`); nothing before the
    /// divert is mounted.
    pub fn health_tick(&self, leases: Arc<[oss_format::NodeLease]>, now_millis: i64) {
        if let Some(watch) = self.watch.get() {
            watch.tick_apart(leases, now_millis);
        }
    }

    /// How often the health check runs
    /// (`serverless.stock.health_check_seconds`); zero when it does not.
    pub(crate) fn health_check(&self) -> Duration {
        Duration::from_secs(self.health_check.load(Ordering::Relaxed))
    }

    /// How old a listed hybrid index may grow before health warns of it
    /// (`serverless.stock.placeholder_warn_seconds`).
    pub(crate) fn placeholder_warn(&self) -> Duration {
        Duration::from_secs(self.placeholder_warn.load(Ordering::Relaxed))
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
pub(super) fn stock_base_of(text: &str) -> Result<Option<&str>, &'static str> {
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
