//! `POST /_serverless/slot_moves/_seal?index=<name>[&lift=true]`: an
//! administrator seals every shard of a concrete index whose slot this
//! cluster's map freezes moving away, through the writers, or lifts
//! the seal while the move has not ended. Each shard is held by its
//! placed owner (taken if no live node holds it), every write it
//! acknowledged published, and its head marked; it then refuses writes on
//! any node that takes it.
//! A shard placed on another live node is sealed there, asked over the
//! transport; the answer is 503 while any shard failed. Asking again once
//! sealed writes nothing.
//!
//! The index's own record is sealed before its shards and unsealed after
//! them (`index.serverless.slot_sealed`), so a node whose map is behind is
//! refused every catalog change of it: one GET and one swap each way.

use std::io::Write as _;
use std::sync::Arc;

use oss_rest::{
    Exception, JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

use oss_meta::{DescriptorStore, Target};

use crate::settings::clusters_live::{LiveClusters, is_local};
use crate::writer::WriterRole;

/// The query parameters a seal takes.
const PARAMS: &[&str] = &["index", "lift"];

/// The most failures an answer names; the rest are counted.
const MAX_NAMED: usize = 16;

/// The longest a seal asks other nodes for, all shards together; shards
/// past it fail, for the caller to ask again.
const SEAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// The bytes a failure's reason is cut to.
const MAX_REASON_BYTES: usize = 512;

/// Seals an index's shards through this node's writer.
struct Seal {
    role: Arc<WriterRole>,
    live: Arc<LiveClusters>,
    descriptors: DescriptorStore,
    /// The bytes a descriptor is read and written in.
    buffer_bytes: usize,
}

impl Seal {
    fn seal(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req
            .param("index")
            .ok_or_else(|| RestError::illegal_argument("[index] names the index to seal"))?;
        let lift = match req.param("lift").as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err(RestError::illegal_argument("[lift] is true or false")),
        };
        if is_local(&name) {
            return Err(refuse(format!(
                "[{name}] is this cluster's own and never moves"
            )));
        }
        let info = self
            .role
            .resolve_index(&name, oss_writer::bulk::Purpose::Write)
            .map_err(|e| RestError::exception(503, e))?
            .ok_or_else(|| {
                RestError::exception(
                    404,
                    // ALLOC: error path; one message.
                    Exception::new(
                        "index_not_found_exception",
                        format!("no such index [{name}]"),
                    ),
                )
            })?;
        if info.name != name {
            return Err(RestError::illegal_argument(format!(
                "[{name}] is an alias: seal each index it names"
            )));
        }
        if info.layout.is_some() {
            return Err(refuse(format!(
                "[{name}] has split its shards, whose seal is not built yet"
            )));
        }
        let mapped = match self.live.routing() {
            Some(Ok(mapped)) => mapped,
            Some(Err(why)) => {
                return Err(RestError::exception(
                    503,
                    Exception::new(
                        "serverless_slot_unavailable_exception",
                        // ALLOC: error path; one message.
                        format!("the slot map does not read ({why}); retry"),
                    ),
                ));
            }
            None => return Err(refuse("this cluster follows no slot map".to_owned())),
        };
        let placed = mapped.map().place_name(&info.name);
        if placed.owner != mapped.this() {
            return Err(refuse(format!(
                "[{}]'s slot is another cluster's",
                info.name
            )));
        }
        if !lift && !placed.frozen {
            return Err(refuse(format!(
                "[{}]'s slot is not frozen moving away: freeze it first",
                info.name
            )));
        }
        if !lift {
            self.mark(req, &info.name, &info.uuid, true)?;
        }
        // ALLOC: one entry a shard that failed, at most the index's shards.
        let mut failed: Vec<(u32, String)> = Vec::new();
        let deadline = std::time::Instant::now()
            .checked_add(SEAL_DEADLINE)
            .unwrap_or_else(std::time::Instant::now);
        for shard in 0..info.shards {
            if let Err(mut why) = self.role.seal_where_held(&info, shard, !lift, deadline) {
                why.truncate(why.floor_char_boundary(MAX_REASON_BYTES));
                failed.push((shard, why));
            }
        }
        // ALLOC: the answer, bounded by MAX_NAMED reasons of MAX_REASON_BYTES.
        let mut out: Vec<u8> = Vec::with_capacity(128);
        out.extend_from_slice(b"{\"index\":");
        write_json_str(&mut out, &info.name)?;
        write!(
            out,
            ",\"sealed\":{},\"shards\":{},\"failed\":{},\"failures\":[",
            !lift,
            info.shards,
            failed.len()
        )?;
        for (i, (shard, why)) in failed.iter().take(MAX_NAMED).enumerate() {
            if i > 0 {
                out.push(b',');
            }
            write!(out, "{{\"shard\":{shard},\"reason\":")?;
            write_json_str(&mut out, why)?;
            out.push(b'}');
        }
        out.extend_from_slice(b"]}");
        // Unsealed only once every shard is: a shard still sealed keeps
        // the record sealed, for the caller to ask again.
        if lift && failed.is_empty() {
            self.mark(req, &info.name, &info.uuid, false)?;
        }
        let status = if failed.is_empty() { 200 } else { 503 };
        resp.send(status, JSON, &out)
    }
}

impl Seal {
    /// Sets (`sealed`) or clears the slot seal in `name`'s record while it
    /// is the incarnation `uuid`; a record already so writes nothing.
    fn mark(
        &self,
        req: &mut Request<'_>,
        name: &str,
        uuid: &str,
        sealed: bool,
    ) -> Result<(), RestError> {
        req.body().reserve(self.buffer_bytes.saturating_mul(2))?;
        // ALLOC: two descriptor buffers, reserved above.
        let mut read = vec![0u8; self.buffer_bytes];
        let mut write = vec![0u8; self.buffer_bytes];
        let value = sealed.then(|| "true".to_owned());
        let requested = [(oss_format::SLOT_SEALED_KEY.to_owned(), value)];
        for _ in 0..MARK_ATTEMPTS {
            let held = self
                .descriptors
                .resolve(name, &mut read)
                .map_err(|e| unavailable(&e))?;
            let Target::Index(record) = held.target else {
                return Err(refuse(format!("[{name}] was deleted while it was sealed")));
            };
            if record.uuid != uuid {
                return Err(refuse(format!("[{name}] was replaced while it was sealed")));
            }
            if record.slot_sealed() == sealed {
                return Ok(());
            }
            let text = crate::settings_route::block::merged(record.settings, &requested)
                .map_err(refuse)?
                .unwrap_or_default();
            let mut next = record.clone();
            next.settings = text.as_bytes();
            next.settings_version = next.settings_version.saturating_add(1);
            if self
                .descriptors
                .update_slot_seal(&next, held.generation, &mut write)
                .map_err(|e| unavailable(&e))?
                .is_some()
            {
                return Ok(());
            }
        }
        Err(refuse(format!(
            "the record of [{name}] kept changing while it was sealed; retry"
        )))
    }
}

/// The tries a seal makes at its record while other changes land first.
const MARK_ATTEMPTS: usize = 4;

fn unavailable(e: &oss_meta::MetaError) -> RestError {
    RestError::exception(
        503,
        // ALLOC: error path; one message.
        Exception::new("serverless_slot_unavailable_exception", e.to_string()),
    )
}

fn refuse(reason: String) -> RestError {
    RestError::exception(
        409,
        Exception::new("serverless_slot_move_exception", reason),
    )
}

/// `router` with the seal route over `role`, the map `live` follows and
/// the catalog `descriptors`, read in buffers of `buffer_bytes`.
///
/// # Errors
///
/// The route is already registered.
pub(crate) fn mount(
    router: Router,
    role: &Arc<WriterRole>,
    live: &Arc<LiveClusters>,
    (descriptors, buffer_bytes): (DescriptorStore, usize),
) -> Result<Router, RouteError> {
    // ALLOC: once a node.
    let seal = Arc::new(Seal {
        role: Arc::clone(role),
        live: Arc::clone(live),
        descriptors,
        buffer_bytes,
    });
    router.route(
        Method::Post,
        "/_serverless/slot_moves/_seal",
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| seal.seal(req, resp),
    )
}
