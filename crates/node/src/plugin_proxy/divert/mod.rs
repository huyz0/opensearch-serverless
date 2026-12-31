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
pub(crate) mod identity;
pub(crate) mod misses;
pub(crate) mod names;
pub mod release;
pub(crate) mod setting;
mod upstream;
pub(crate) mod watch;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oss_meta::{ChangeStripes, DescriptorStore, Snapshot, Target};
use oss_rest::{Diverting, Exception, Request, Response, RestError, Router};

use ask::{ASK_TIMEOUT, SettingsOfName};
use forward::Forward;
use holds::{Holds, Place};
use misses::{Catalog, Found, Misses, Unread};
pub use upstream::Upstream;
#[cfg(test)]
use upstream::parse_origin;

/// The wait for a connect to the stock cluster.
const CONNECT: Duration = Duration::from_secs(3);
/// The wait for its answer's head and each read after.
const TIMEOUT: Duration = Duration::from_secs(300);
/// The register bytes read to tell a name absent: a larger register is
/// present, which is all a lookup needs.
const FIND_BYTES: usize = 4 << 10;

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
            Place::Reroutes(_) | Place::TooMany
                if self
                    .upstream
                    .forward_default_pipeline
                    .load(Ordering::Relaxed) =>
            {
                Ok(true)
            }
            // ALLOC: error path; one message. The pipeline is not named: the
            // answer may have been given to another client's credentials.
            Place::Reroutes(_) => Err(RestError::exception(
                400,
                Exception::new(
                    "illegal_argument_exception",
                    format!(
                        "[{name}] is a stock index with a default pipeline, which may send documents to another index the stock cluster would create; write to it through the stock cluster's endpoint (serverless.stock.forward_default_pipeline)"
                    ),
                ),
            )),
            // ALLOC: error path; one message.
            Place::TooMany => Err(RestError::exception(
                400,
                Exception::new(
                    "illegal_argument_exception",
                    format!(
                        "[{name}] names more stock indices than a route node checks for a default pipeline; write to it through the stock cluster's endpoint"
                    ),
                ),
            )),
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
    let identity = upstream.identity();
    let ask = SettingsOfName {
        upstream: Arc::clone(upstream),
        agent: identity.agent(CONNECT, ASK_TIMEOUT),
        own: identity.own(CONNECT, ASK_TIMEOUT),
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
        agent: identity.agent(CONNECT, TIMEOUT),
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
    let upstream = &config.live.stock_upstream;
    identity::install(upstream, &config.stock_identity, config.security)?;
    let look = watch::CatalogLook {
        catalog: Registers {
            descriptors: config
                .registers
                .descriptors(Arc::clone(store), &config.base, config.delete_mode)
                .map_err(store_error)?,
            stripes: config
                .registers
                .stripes(Arc::clone(store), &config.base)
                .map_err(store_error)?,
        },
        store: Arc::clone(store),
        base: config.base.clone(),
        upstream: Arc::clone(upstream),
    };
    // A second assembly of the node keeps the first's check.
    let _ = upstream.watch.set(Arc::new(watch::Watch::new(
        upstream,
        (store, &config.base, &config.node_id),
        Box::new(look),
        upstream.identity().own(CONNECT, TIMEOUT),
        budget.clone(),
    )));
    // The slot divert first: a name another serverless cluster owns is
    // never looked up here, nor asked of the stock cluster.
    let router = crate::plugin_proxy::slots::mount(
        router,
        &config.live.clusters,
        oss_rest::ServerConfig::default().max_content_length,
    );
    let moving = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(store_error)?;
    let router = crate::plugin_proxy::slots::moves::mount(router, &config.live.clusters, moving)
        .map_err(crate::assemble::AssembleError::Route)?;
    let router = mount(
        router,
        upstream,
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
