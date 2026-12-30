//! The names a request's items give (bulk actions, multi get docs, multi
//! search headers, multi term vectors docs), placed one by one: an item
//! naming an index or alias another serverless cluster holds is refused
//! on its own, and the rest of the request is served. Writes to an index
//! this node still holds are refused too when the map places its name
//! elsewhere, so a name never takes writes in two clusters.

use std::sync::Arc;

use oss_rest::{Continued, Exception, ItemPlace, Request, Response, RestError};

use super::forward::Forward;
use super::unread;
use crate::plugin_proxy::relay::HOP_HEADER;
use crate::settings::clusters_live::{LiveClusters, Mapped, elsewhere, is_local};

/// The slot map's placement of item names and of continuation ids.
pub(super) struct SlotItems {
    live: Arc<LiveClusters>,
    forward: Arc<Forward>,
}

impl std::fmt::Debug for SlotItems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotItems").finish_non_exhaustive()
    }
}

impl SlotItems {
    /// The placement of the map `live` follows, continuations sent on
    /// through `forward`.
    pub(super) fn new(live: Arc<LiveClusters>, forward: Arc<Forward>) -> Self {
        Self { live, forward }
    }
}

impl ItemPlace for SlotItems {
    /// Without a map, or while the map does not read, every name is served
    /// here, as an unmarked request's path is.
    fn place(&self, name: &str) -> Result<(), (u16, Exception)> {
        if is_local(name) {
            return Ok(());
        }
        let Some(Ok(mapped)) = self.live.routing() else {
            return Ok(());
        };
        if mapped.map().place_name(name).owner == mapped.this() {
            return Ok(());
        }
        Err((
            400,
            Exception::new("illegal_argument_exception", elsewhere(name)),
        ))
    }

    fn holder(&self, name: &str) -> Option<String> {
        if is_local(name) {
            return None;
        }
        let Some(Ok(mapped)) = self.live.routing() else {
            return None;
        };
        let owner = mapped.map().place_name(name).owner;
        // ALLOC: one cluster id, on a name another cluster holds.
        (owner != mapped.this()).then(|| owner.to_owned())
    }

    /// This cluster's id while a map reads: ids made without one carry no
    /// tag and are served wherever they are sent.
    fn tag(&self) -> Option<String> {
        match self.live.routing() {
            // ALLOC: one cluster id a continuation made.
            Some(Ok(mapped)) => Some(mapped.this().to_owned()),
            _ => None,
        }
    }

    /// Without a map every id is served here (a foreign one then finds no
    /// view); a marked request is never sent on, so its tag must be this
    /// cluster's.
    fn continued(&self, req: &Request<'_>, tag: &str) -> Result<Continued, RestError> {
        continued_under(self.live.routing(), req.header(HOP_HEADER).is_some(), tag)
    }

    fn others(&self, req: &Request<'_>) -> Result<Vec<String>, RestError> {
        others_under(self.live.routing(), req.header(HOP_HEADER).is_some())
    }

    fn ask(
        &self,
        req: &mut Request<'_>,
        tag: &str,
        question: (oss_rest::Method, &str, &[u8]),
    ) -> Result<oss_rest::Asked, RestError> {
        self.forward.ask(tag, req, question)
    }

    fn send_on(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        tag: &str,
        body: Vec<u8>,
    ) -> Result<(), RestError> {
        self.forward.send_read(tag, req, resp, body)
    }
}

/// The other clusters with an origin, over `routing`, the map as read: none
/// for a request `marked` as a hop, which asks no other, or without a map.
///
/// # Errors
///
/// The map does not read, on a request not marked: `503`, rather than a
/// listing that leaves other clusters out.
pub(super) fn others_under(
    routing: Option<Result<Arc<Mapped>, String>>,
    marked: bool,
) -> Result<Vec<String>, RestError> {
    match routing {
        _ if marked => Ok(Vec::new()),
        // ALLOC: one id a cluster, at most MAX_CLUSTERS.
        Some(Ok(mapped)) => Ok(mapped.others().map(str::to_owned).collect()),
        Some(Err(_)) => Err(unread()),
        None => Ok(Vec::new()),
    }
}

/// Where a continuation tagged `tag` is served, over `routing`, the map as
/// read, for a request `marked` as a hop or not.
///
/// # Errors
///
/// The map does not read: `503`.
pub(super) fn continued_under(
    routing: Option<Result<Arc<Mapped>, String>>,
    marked: bool,
    tag: &str,
) -> Result<Continued, RestError> {
    match routing {
        None => Ok(Continued::Here),
        Some(Err(_)) => Err(unread()),
        Some(Ok(mapped)) => Ok(continued_at(
            mapped.this(),
            mapped.origin(tag).is_some(),
            marked,
            tag,
        )),
    }
}

/// Where a continuation tagged `tag` is served by cluster `this`, the tag
/// naming a cluster with an origin when `known`, the request `marked` as
/// sent by another cluster.
pub(super) fn continued_at(this: &str, known: bool, marked: bool, tag: &str) -> Continued {
    if tag == this {
        Continued::Here
    } else if marked || !known {
        Continued::Gone
    } else {
        Continued::Elsewhere
    }
}
