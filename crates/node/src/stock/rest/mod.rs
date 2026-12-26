//! The stock member's HTTP front (spec `docs/specs/stock-rest`).
//!
//! It answers a few requests itself, from this node's applied state, and
//! forwards every other request to a Java node, so a client sees the
//! cluster's own answers through it.

mod create;
mod forward;
pub(crate) mod health;
mod https;
mod java_order;
mod json;
mod listen;
mod params;
mod resolve;
mod state;
mod upstreams;
mod view;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use super::catalog::marker;
use super::catalog::settings::RecordStore;
use super::committed::Committed;
use super::data_plane::zone_shortfall;

pub(crate) use listen::{check, serve};
pub(crate) use upstreams::OverTransport;

/// The `Content-Type` of a JSON answer, as Java sends it.
const JSON: &str = "application/json; charset=UTF-8";

/// `after` from now; a wait too long for the clock ends in about a century.
pub(crate) fn deadline(after: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(after)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 86_400)))
        .unwrap_or(now)
}

/// Where a request this node does not answer goes.
pub(crate) trait Forward: Send + Sync {
    /// Sends `req` to a Java node and relays its answer to `resp`.
    ///
    /// # Errors
    ///
    /// No Java node reachable, named.
    fn forward(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError>;

    /// As [`Forward::forward`], for a request whose body's first bytes,
    /// `read`, the caller has read: they go first, then the rest.
    ///
    /// # Errors
    ///
    /// As [`Forward::forward`].
    fn forward_after(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        read: Vec<u8>,
    ) -> Result<(), RestError>;

    /// As [`Forward::forward`], sending the body `make` gives in place of
    /// the request's own, which the caller has read; it is at most `most`
    /// bytes. `make` runs only once a Java node may take the request, a
    /// forward slot is held and `most` is within the Java nodes' bound, so
    /// what it writes is never written for a request that cannot go on.
    ///
    /// # Errors
    ///
    /// As [`Forward::forward`], or what `make` refuses.
    fn forward_made(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        most: usize,
        make: Make<'_>,
    ) -> Result<(), RestError>;

    /// As [`Forward::forward_made`], for a request Java must first judge
    /// with nothing written: `prepare` (run as `make` would be) gives a
    /// probe sent to a Java node, its query and media type fixed, and its
    /// answer read here. An answer `passed` takes makes the request's own
    /// body with `then`, sent to the same node, its answer relayed; any
    /// other answer is relayed as Java gave it, and `then` never runs.
    ///
    /// # Errors
    ///
    /// As [`Forward::forward_made`], or what `prepare` or `then` refuses.
    fn forward_probed(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        most: usize,
        prepare: Prepare<'_>,
    ) -> Result<(), RestError>;
}

/// The body a request is sent on with, made once it can go.
pub(crate) type Make<'a> = Box<dyn FnOnce() -> Result<Vec<u8>, RestError> + 'a>;

/// A request judged by a probe first, made once it can go.
pub(crate) type Prepare<'a> = Box<dyn FnOnce() -> Result<Probed<'a>, RestError> + 'a>;

/// A probe, how its answer is judged, and the request it stands for.
pub(crate) struct Probed<'a> {
    /// The probe's body.
    pub(crate) probe: Vec<u8>,
    /// Whether the probe's answer, its status and whole body, lets the
    /// request go on.
    pub(crate) passed: fn(u16, &[u8]) -> bool,
    /// The request's own body, made once the probe passed.
    pub(crate) then: Make<'a>,
    /// The node tried first, when it serves HTTP.
    pub(crate) first: Option<String>,
}

/// What the routes read.
pub(crate) struct Front {
    pub(crate) committed: Arc<Committed>,
    pub(crate) forward: Arc<dyn Forward>,
    pub(crate) waiters: Waiters,
    /// What the Java nodes said about themselves.
    pub(crate) upstreams: Arc<upstreams::Upstreams>,
    /// Whether the listener is on a loopback address.
    pub(crate) loopback: bool,
    /// Where an index's serverless settings records go: `None` on a member
    /// serving no storage mode, which refuses a serverless create.
    pub(crate) records: Option<Arc<dyn RecordStore>>,
    /// Creates read and checked here at once.
    pub(crate) creates: Waiters,
}

/// The requests of one kind that may hold an HTTP worker at once: local
/// reads that wait, or forwarded requests (which wait on a Java node). Each
/// holds its worker until it answers, so each kind is bounded below the
/// worker count: past the bound one is refused with 429 rather than
/// starving every request.
pub(crate) struct Waiters {
    held: AtomicUsize,
    max: usize,
    what: &'static str,
}

/// One held wait, given back on drop.
pub(crate) struct Permit<'a>(&'a Waiters);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Waiters {
    /// At most `max` waiting local reads at once.
    pub(crate) fn new(max: usize) -> Self {
        Self::named(max, "waiting local reads")
    }

    /// At most `max` of `what` at once.
    pub(crate) fn named(max: usize, what: &'static str) -> Self {
        Self {
            held: AtomicUsize::new(0),
            max,
            what,
        }
    }

    /// A wait slot, or a 429 when all are held.
    ///
    /// # Errors
    ///
    /// Every slot held.
    pub(crate) fn hold(&self) -> Result<Permit<'_>, RestError> {
        let taken = self
            .held
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max).then(|| n.saturating_add(1))
            });
        match taken {
            Ok(_) => Ok(Permit(self)),
            Err(_) => Err(RestError::exception(
                429,
                oss_rest::Exception::new(
                    "rejected_execution_exception",
                    format!(
                        "this node already holds {} {}; retry, or wait with a shorter timeout",
                        self.max, self.what
                    ),
                ),
            )),
        }
    }
}

impl Front {
    /// Whether a local read is answered here rather than forwarded: not
    /// when the cluster runs the security plugin, which must judge every
    /// request; and, until the Java nodes have said whether it does, only
    /// on a loopback listener.
    ///
    /// # Errors
    ///
    /// A named 503 off loopback while that is not known.
    fn native(&self) -> Result<bool, RestError> {
        match self.upstreams.known() {
            Some(known) if known.security => Ok(false),
            Some(known) if known.checked => Ok(true),
            _ if self.loopback => Ok(true),
            _ => Err(forward::unavailable(
                "this node does not know yet whether the cluster runs the security plugin; retry shortly",
            )),
        }
    }

    fn health(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if !self.native()? || !params::local(req)? {
            return self.forward.forward(req, resp);
        }
        let ask = health::Ask::read(req)?;
        let (status, body) = health::answer(&ask, &self.committed, &self.waiters)?;
        resp.send(status, JSON, &body)
    }

    /// What no route takes: an index create naming a storage mode is
    /// rewritten for the Java manager, everything else forwarded.
    fn other(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let Some(name) = create::target(req) else {
            return self.forward.forward(req, resp);
        };
        // Held while the body is read and checked, not while Java answers.
        let creating = self.creates.hold()?;
        let body = match create::read(req)? {
            create::Read::Start(read) if create::mentions(&read) => {
                return Err(create::refused(format!(
                    "a create naming [{}] is read whole on a Rust node, at most {} bytes; \
                     create the index with its settings, then put its mappings",
                    marker::mode_key(),
                    create::MAX_BODY
                )));
            }
            create::Read::Start(read) => {
                drop(creating);
                return self.forward.forward_after(req, resp, read);
            }
            create::Read::Whole(body) => body,
        };
        let len = body.len();
        if !create::mentions(&body) {
            drop(creating);
            return self
                .forward
                .forward_made(req, resp, len, Box::new(|| Ok(body)));
        }
        req.body()
            .reserve(len.saturating_mul(create::HELD_PER_BYTE))?;
        let Some(asked) = create::Create::read(&body)? else {
            drop(creating);
            return self
                .forward
                .forward_made(req, resp, len, Box::new(|| Ok(body)));
        };
        asked.narrow()?;
        create::valid_name(&name)?;
        drop(creating);
        let most = len.saturating_add(create::REWRITE_EXTRA);
        self.forward
            .forward_probed(req, resp, most, Box::new(move || self.create(&name, asked)))
    }

    /// The probe that has Java authorize the create of `name` as `asked`,
    /// and the create itself, its settings record written only once Java
    /// has authorized it: run only once a Java node may take the create.
    fn create<'a>(&'a self, name: &str, asked: create::Create) -> Result<Probed<'a>, RestError> {
        let mode = marker::mode_key();
        let Some(records) = &self.records else {
            return Err(create::refused(format!(
                "this node serves no storage mode, so it cannot create an index with \
                 [{mode}]; send the create to a Rust node started with \
                 [serverless.node.stock_storage]"
            )));
        };
        let Some(state) = view::now(&self.committed).state else {
            return Err(forward::unavailable(
                "this node has applied no cluster state yet",
            ));
        };
        if name.starts_with('.') {
            // The security plugin may rename a create of a dashboards
            // index to a tenant's, so the name judged here is not Java's.
            return Err(create::refused(format!(
                "[{mode}] cannot be set on an index whose name starts with '.'"
            )));
        }
        if state.metadata.indices.get(name).is_some() {
            return Err(RestError::exception(
                400,
                oss_rest::Exception::new(
                    "resource_already_exists_exception",
                    format!("index [{name}] already exists"),
                ),
            ));
        }
        if state
            .metadata
            .indices
            .iter()
            .any(|(_, index)| index.aliases.get(name).is_some())
        {
            return Err(RestError::exception(
                400,
                oss_rest::Exception::new(
                    "invalid_index_name_exception",
                    format!("Invalid index name [{name}], already exists as alias"),
                ),
            ));
        }
        let id = create::record_id()?;
        let split = create::split(&asked, &id)?;
        let (Some(storage), Some(record)) = (split.storage, split.record) else {
            return Err(create::refused(format!("[{mode}] is not set")));
        };
        // A quorum log spans three zones: with fewer it never leaves its
        // degraded state.
        if storage.caps().quorum_log
            && let Some(why) = zone_shortfall(&state)
        {
            return Err(create::refused(why));
        }
        let probe = asked.body(storage, &id, true)?;
        let index = name.to_owned();
        let then = move || {
            if let Err(why) = records.write(&id, &record) {
                oss_obs::warn!(
                    "stock create: settings record not written",
                    index = index.as_str(),
                    why = why.as_str()
                );
                return Err(RestError::exception(
                    503,
                    oss_rest::Exception::new(
                        "stock_create_failed_exception",
                        "the index's settings record could not be written; retry",
                    ),
                ));
            }
            asked.body(storage, &id, false)
        };
        // The manager answers a probe it refused itself; another node sums
        // up the transport hop with detailed errors off.
        let first = state.nodes.cluster_manager.as_ref().and_then(|id| {
            self.upstreams
                .known()
                .and_then(|known| known.by_node.get(id).cloned())
        });
        Ok(Probed {
            probe,
            passed: create::authorized,
            then: Box::new(then),
            first,
        })
    }

    fn state(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if !self.native()? || !params::local(req)? {
            return self.forward.forward(req, resp);
        }
        let ask = state::Ask::read(req)?;
        let body = state::answer(&ask, &self.committed, &self.waiters)?;
        resp.send(200, JSON, &body)
    }
}

/// The member's routes: the local reads, and every other request forwarded.
/// Each native route takes its parameters only once it knows it answers; a
/// forwarded request is checked by the Java node.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn router(front: &Arc<Front>) -> Result<Router, RouteError> {
    let mut router = Router::new();
    for path in ["/_cluster/health", "/_cluster/health/{index}"] {
        let front = Arc::clone(front);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            health::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| front.health(req, resp),
        )?;
    }
    for path in [
        "/_cluster/state",
        "/_cluster/state/{metric}",
        "/_cluster/state/{metric}/{indices}",
    ] {
        let front = Arc::clone(front);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            state::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| front.state(req, resp),
        )?;
    }
    let front = Arc::clone(front);
    Ok(
        router.with_fallback(move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            front.other(req, resp)
        }),
    )
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
