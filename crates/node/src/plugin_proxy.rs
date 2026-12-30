//! Requests for plugins that are not ported, proxied to a Java node.
//!
//! The Rust node serves no ISM, alerting, anomaly detection, ML Commons or
//! learning-to-rank endpoint; the Java shell runs those plugins, so a request
//! under their prefixes is handed to a configured Java upstream and its
//! answer handed back (ADR 0046). The proxy streams in both directions
//! through one small buffer, makes no object-store request, and is off unless
//! an upstream is set.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_rest::{Exception, Request, Response, RestError, Router};

#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub mod divert;
pub(crate) mod relay;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub(crate) mod slots;

/// Whether the slot divert classifies route `pattern`: every root route
/// naming indices past its first segment must be placed by them, or listed
/// as naming none, so a new route cannot serve another serverless
/// cluster's names here unnoticed.
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#[doc(hidden)]
pub fn slot_route_classified(pattern: &str) -> bool {
    slots::route_classified(pattern)
}

/// The prefixes of the plugins whose endpoints live only in the Java shell.
pub const PLUGIN_PREFIXES: [&str; 4] = [
    "/_plugins/_alerting",
    "/_opendistro/_alerting",
    "/_plugins/_anomaly_detection",
    "/_opendistro/_anomaly_detection",
];

/// How long an upstream that refused a connect is skipped.
const SKIP_MILLIS: i64 = 5_000;
/// What the proxy is set with.
#[derive(Debug, Clone)]
pub struct ProxySettings {
    /// `http://` or `https://` bases of Java nodes, without userinfo.
    pub upstreams: Vec<String>,
    /// The most a request body may be.
    pub max_request_bytes: u64,
    /// The wait for a connect and for the answer's head, and each read after.
    pub timeout: Duration,
}

/// A setting that cannot be used.
#[derive(Debug, PartialEq, Eq)]
pub struct BadUpstream(pub String);

struct Upstream {
    base: String,
    /// Until when (epoch millis) it is skipped.
    down_until: AtomicI64,
}

/// The proxy: the upstream rotation and the HTTP agent.
pub struct PluginProxy {
    agent: ureq::Agent,
    upstreams: Vec<Upstream>,
    next: AtomicUsize,
    max_request_bytes: u64,
    start: Instant,
}

impl PluginProxy {
    /// A proxy over `settings`, or an error naming an upstream that is not an
    /// `http(s)` origin without userinfo, path or query.
    ///
    /// # Errors
    ///
    /// [`BadUpstream`] for the first upstream that cannot be used.
    pub fn new(settings: &ProxySettings) -> Result<Self, BadUpstream> {
        // ALLOC: startup only; one entry an upstream.
        let mut upstreams = Vec::new();
        for raw in &settings.upstreams {
            upstreams.push(Upstream {
                base: origin(raw)?,
                down_until: AtomicI64::new(0),
            });
        }
        let agent = relay::agent(settings.timeout, settings.timeout);
        Ok(Self {
            agent,
            upstreams,
            next: AtomicUsize::new(0),
            max_request_bytes: settings.max_request_bytes,
            start: Instant::now(),
        })
    }

    /// `router` with the prefix routes of every plugin not ported, when there
    /// is an upstream; unchanged otherwise.
    ///
    /// # Errors
    ///
    /// [`oss_rest::RouteError`] when a prefix cannot be registered.
    pub fn register(self: &Arc<Self>, mut router: Router) -> Result<Router, oss_rest::RouteError> {
        if self.upstreams.is_empty() {
            return Ok(router);
        }
        for prefix in PLUGIN_PREFIXES {
            let proxy = Arc::clone(self);
            router = router.prefix(
                prefix,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| proxy.handle(req, resp),
            )?;
        }
        Ok(router)
    }

    fn now_millis(&self) -> i64 {
        i64::try_from(self.start.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    /// The upstreams in the order to try: the next in turn first, those
    /// skipped for a recent refusal last.
    fn order(&self) -> Vec<usize> {
        let n = self.upstreams.len();
        let first = self
            .next
            .fetch_add(1, Ordering::Relaxed)
            .checked_rem(n)
            .unwrap_or(0);
        let now = self.now_millis();
        // ALLOC: one index an upstream, a handful, once a proxied request.
        let (mut up, down): (Vec<usize>, Vec<usize>) = (0..n)
            .map(|i| first.saturating_add(i).checked_rem(n).unwrap_or(0))
            .partition(|&i| self.upstreams[i].down_until.load(Ordering::Relaxed) <= now);
        up.extend(down);
        up
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        check_target(req.raw_path(), req.raw_query())?;
        let declared = req.body().declared_length();
        if declared.is_some_and(|n| n > self.max_request_bytes) {
            return Err(RestError::too_large());
        }
        // ALLOC: one chunk buffer a proxied request, CHUNK bytes, reserved first.
        req.body().reserve(relay::CHUNK)?;
        let mut chunk = vec![0u8; relay::CHUNK];
        let mut last = None;
        for i in self.order() {
            let upstream = &self.upstreams[i];
            match relay::send(
                &self.agent,
                &upstream.base,
                req,
                declared,
                self.max_request_bytes,
            ) {
                Ok(answer) => return relay::relay(answer, resp, &mut chunk),
                Err(relay::Failed::Connect(e)) if req.body().bytes_read() == 0 => {
                    upstream.down_until.store(
                        self.now_millis().saturating_add(SKIP_MILLIS),
                        Ordering::Relaxed,
                    );
                    last = Some(e);
                }
                Err(relay::Failed::Connect(e) | relay::Failed::Other(e)) => {
                    return Err(bad_gateway(&e));
                }
                Err(relay::Failed::TooLarge) => return Err(RestError::too_large()),
                Err(relay::Failed::Target(e)) => {
                    return Err(RestError::exception(
                        400,
                        Exception::new("illegal_argument_exception", e),
                    ));
                }
                Err(relay::Failed::Timeout) => return Err(timed_out()),
            }
        }
        Err(bad_gateway(
            &last.unwrap_or_else(|| "no upstream".to_owned()),
        ))
    }
}

/// `raw` as an origin: `http(s)://host[:port]`, nothing after, no userinfo.
fn origin(raw: &str) -> Result<String, BadUpstream> {
    let bad = || BadUpstream(raw.to_owned());
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .ok_or_else(bad)?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ', '\\']) {
        return Err(bad());
    }
    let scheme = if raw.starts_with("https://") {
        "https"
    } else {
        "http"
    };
    Ok(format!("{scheme}://{rest}"))
}

/// Refuses a path or query that could aim the request somewhere else.
fn check_target(path: &str, query: &str) -> Result<(), RestError> {
    let control = |s: &str| s.bytes().any(|b| b < 0x20 || b == 0x7f);
    let lower = path.to_ascii_lowercase();
    let tricky = lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%2e")
        || path.contains('\\');
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let last = segments.len().saturating_sub(1);
    let dots = segments
        .iter()
        .enumerate()
        .any(|(i, s)| *s == ".." || *s == "." || (s.is_empty() && i != last));
    if control(path) || control(query) || tricky || dots {
        return Err(RestError::exception(
            400,
            Exception::new(
                "illegal_argument_exception",
                "the request path cannot be proxied",
            ),
        ));
    }
    Ok(())
}

fn bad_gateway(why: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        502,
        Exception::new(
            "plugin_upstream_unavailable",
            format!("no plugin upstream answered: {why}"),
        ),
    )
}

fn timed_out() -> RestError {
    RestError::exception(
        504,
        Exception::new(
            "plugin_upstream_timeout",
            "the plugin upstream did not answer in time",
        ),
    )
}
