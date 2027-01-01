//! A route node of one of several serverless clusters behind one endpoint
//! (spec `docs/specs/serverless-clusters`): a request whose
//! path names only another cluster's names goes to that cluster's route
//! nodes, marked as a hop, and its answer comes back unchanged.
//!
//! The decision is a divert ([`oss_rest::Divert`]) asked ahead of the stock
//! divert, from the method, path and headers alone: a name in another
//! cluster's slot costs no catalog read and no question to the stock
//! cluster. Names come from the path's first segment ([`names`]); a
//! request naming two clusters' names is refused, and one naming none, or
//! a pattern, stays here. A marked request is never forwarded again
//! ([`hop`]). Without a map nothing is placed and the node is what it is
//! without it; while the map set does not read, an unmarked request stays
//! here (its creates are refused) and a marked one is answered `503`.

mod forward;
mod hop;
mod items;
mod move_kinds;
pub(crate) mod moves;
mod names;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use oss_rest::{Diverting, Exception, Request, Response, RestError, Router};

use crate::plugin_proxy::relay::{self, HOP_HEADER};
use crate::settings::clusters_live::{LiveClusters, Mapped};
use forward::Forward;

/// The wait for a connect to another cluster.
const CONNECT: Duration = Duration::from_secs(3);
/// The wait for its answer's head and each read after.
const TIMEOUT: Duration = Duration::from_secs(300);

/// The divert: requests naming only another serverless cluster's names.
struct Slots {
    live: Arc<LiveClusters>,
}

impl oss_rest::Divert for Slots {
    fn diverts(&self, req: &Diverting<'_>) -> Result<bool, RestError> {
        let routing = self.live.routing();
        if routing.is_none() && req.header(HOP_HEADER).is_none() {
            return Ok(false);
        }
        let Some(names) = names::named(req.path()) else {
            return Ok(false);
        };
        sends(routing, req.header(HOP_HEADER), &names)
    }
}

/// Whether a request naming `names`, marked `marker`, is sent to another
/// cluster under `routing`.
///
/// # Errors
///
/// As [`hop::received`] for a marked request, `503` for one marked while
/// the map does not read, and [`owner`]'s refusal.
fn sends(
    routing: Option<Result<Arc<Mapped>, String>>,
    marker: Option<&str>,
    names: &[String],
) -> Result<bool, RestError> {
    if let Some(marker) = marker {
        let mapped = match routing {
            Some(Err(_)) => return Err(unread()),
            Some(Ok(mapped)) => Some(mapped),
            None => None,
        };
        hop::received(marker, names, mapped.as_deref())?;
        return Ok(false);
    }
    match routing {
        None | Some(Err(_)) => Ok(false),
        Some(Ok(mapped)) => Ok(owner(&mapped, names)?.is_some()),
    }
}

/// Whether the slot divert classifies route `pattern`: a root route naming
/// indices past its first segment is placed by them or listed as naming
/// none.
pub(crate) fn route_classified(pattern: &str) -> bool {
    names::classified(pattern)
}

/// The cluster that owns every one of `names`, when it is not this one.
///
/// # Errors
///
/// `names` belong to two clusters: `400`.
fn owner<'a>(mapped: &'a Mapped, names: &[String]) -> Result<Option<&'a str>, RestError> {
    let mut owner: Option<&str> = None;
    for name in names {
        let at = mapped.map().place_name(name).owner;
        match owner {
            Some(seen) if seen != at => return Err(spans(mapped, names)),
            _ => owner = Some(at),
        }
    }
    Ok(owner.filter(|o| *o != mapped.this()))
}

/// The refusal of a path naming two clusters' names: it lists the names
/// this cluster does not hold, or every name when it holds none of them.
fn spans(mapped: &Mapped, names: &[String]) -> RestError {
    let foreign = names
        .iter()
        .filter(|name| mapped.map().place_name(name).owner != mapped.this())
        .map(String::as_str)
        // ALLOC: error path; the names, bounded by the path.
        .collect::<Vec<_>>()
        .join(",");
    RestError::exception(
        400,
        Exception::new(
            "illegal_argument_exception",
            crate::settings::clusters_live::elsewhere(&foreign),
        ),
    )
}

/// What a request answers while the map a node holds does not read.
fn unread() -> RestError {
    RestError::exception(
        503,
        Exception::new(
            "serverless_slot_unavailable_exception",
            "this node's slot map does not read, so the request is not placed; retry",
        ),
    )
}

/// What a request answers when it cannot be sent now and nothing of it
/// was applied.
fn retry(why: &'static str) -> RestError {
    RestError::exception(
        503,
        Exception::new("serverless_slot_unavailable_exception", why),
    )
}

/// `router` with the slot divert over the map `live` follows, a forwarded
/// body at most `max_body` bytes. Mount it before the stock divert.
pub(crate) fn mount(router: Router, live: &Arc<LiveClusters>, max_body: u64) -> Router {
    // ALLOC: once a node.
    let forward = Arc::new(Forward {
        live: Arc::clone(live),
        agent: relay::agent(CONNECT, TIMEOUT),
        in_flight: AtomicUsize::new(0),
        max_body,
    });
    router
        .with_item_place(Arc::new(items::SlotItems::new(
            Arc::clone(live),
            Arc::clone(&forward),
        )))
        .with_divert(
            // ALLOC: once a node.
            Arc::new(Slots {
                live: Arc::clone(live),
            }),
            move |req: &mut Request<'_>, resp: &mut Response<'_>| forward.handle(req, resp),
        )
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
