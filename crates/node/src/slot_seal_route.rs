//! `POST /_serverless/slot_moves/_seal?index=<name>[&lift=true][&move=<id>]`: an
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
//! refused every catalog change of it: one GET and one swap each way. A
//! seal naming `move`, a slot move's record id, writes that id beside the
//! seal (`index.serverless.sealed_by_move`), and the move's automatic retire
//! deletes only copies its own seal names; a seal naming no move clears
//! it, and so does a lift.

use std::io::Write as _;
use std::sync::Arc;

use oss_rest::{
    Exception, JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

use oss_meta::{DescriptorStore, Target};

use crate::settings::clusters_live::{LiveClusters, is_local};
use crate::writer::WriterRole;

/// The query parameters a seal takes.
const PARAMS: &[&str] = &["index", "lift", "move"];

/// The most bytes of a move id a seal names.
const MAX_MOVE_BYTES: usize = 256;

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
        let by = req.param("move");
        if let Some(id) = &by {
            let ok = (1..=MAX_MOVE_BYTES).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            if lift || !ok {
                return Err(RestError::illegal_argument(format!(
                    "[move] names a slot move's record id, 1 to {MAX_MOVE_BYTES} letters, digits, '-', '_' or '.', and only on a seal"
                )));
            }
        }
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
            self.mark(req, &info.name, &info.uuid, (true, by.as_deref()))?;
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
            self.mark(req, &info.name, &info.uuid, (false, None))?;
        }
        let status = if failed.is_empty() { 200 } else { 503 };
        resp.send(status, JSON, &out)
    }
}

impl Seal {
    /// Sets (`sealed`) or clears the slot seal in `name`'s record while it
    /// is the incarnation `uuid`, with the move it names, if any; a record
    /// already so writes nothing. Read
    /// in 64 KiB buffers first, in `buffer_bytes` ones only for a record
    /// that does not fit.
    fn mark(
        &self,
        req: &mut Request<'_>,
        name: &str,
        uuid: &str,
        sealed: (bool, Option<&str>),
    ) -> Result<(), RestError> {
        for bytes in [FIRST_BUFFER_BYTES.min(self.buffer_bytes), self.buffer_bytes] {
            req.body().reserve(bytes.saturating_mul(2))?;
            // ALLOC: two descriptor buffers, reserved above.
            let mut read = vec![0u8; bytes];
            let mut write = vec![0u8; bytes];
            match self.mark_in((name, uuid, sealed), &mut read, &mut write) {
                Err(Failed::Store(e)) if e.is_short_buffer() && bytes < self.buffer_bytes => {
                    req.body().release(bytes.saturating_mul(2));
                }
                Err(Failed::Store(e)) => return Err(unavailable(&e.to_string())),
                Err(Failed::Refused(e)) => return Err(e),
                Ok(()) => return Ok(()),
            }
        }
        Err(unavailable("the record does not fit a descriptor buffer"))
    }

    fn mark_in(
        &self,
        (name, uuid, (sealed, by)): (&str, &str, (bool, Option<&str>)),
        read: &mut [u8],
        write: &mut [u8],
    ) -> Result<(), Failed> {
        // ALLOC: one setting, the key and its value.
        let requested = [
            (
                oss_format::SLOT_SEALED_KEY.to_owned(),
                sealed.then(|| "true".to_owned()),
            ),
            (
                oss_format::SEALED_BY_MOVE_KEY.to_owned(),
                by.filter(|_| sealed).map(str::to_owned),
            ),
        ];
        let by = by.filter(|_| sealed);
        let as_asked = |r: &oss_format::IndexRecord<'_>| {
            r.slot_sealed() == sealed && r.sealed_by_move().as_deref() == by
        };
        for _ in 0..MARK_ATTEMPTS {
            let held = self
                .descriptors
                .resolve(name, read)
                .map_err(Failed::Store)?;
            let Target::Index(record) = held.target else {
                return Err(Failed::Refused(refuse(format!(
                    "[{name}] was deleted while it was sealed"
                ))));
            };
            if record.uuid != uuid {
                return Err(Failed::Refused(refuse(format!(
                    "[{name}] was replaced while it was sealed"
                ))));
            }
            if as_asked(&record) {
                return Ok(());
            }
            // ALLOC: the record's settings once more, bounded by the record.
            let merged = crate::settings_route::block::merged(record.settings, &requested)
                .map_err(|why| Failed::Refused(refuse(why)))?;
            // ALLOC: one copy of the record to change its settings.
            let mut next = record.clone();
            if let Some(text) = &merged {
                next.settings = text.as_bytes();
            }
            // Written only when it reads back as asked: settings the key
            // cannot be set in or cleared from are never swapped in.
            if merged.is_none() || !as_asked(&next) {
                return Err(Failed::Refused(RestError::exception(
                    500,
                    Exception::new(
                        "serverless_slot_move_exception",
                        // ALLOC: error path; one message.
                        format!("the seal of [{name}] does not read back from its settings"),
                    ),
                )));
            }
            next.settings_version = next.settings_version.saturating_add(1);
            if self
                .descriptors
                .update_slot_seal(&next, held.generation, write)
                .map_err(Failed::Store)?
                .is_some()
            {
                return Ok(());
            }
        }
        Err(Failed::Refused(unavailable(&format!(
            "the record of [{name}] kept changing while it was sealed; retry"
        ))))
    }
}

/// Why a seal's record was not marked.
enum Failed {
    Store(oss_meta::MetaError),
    Refused(RestError),
}

/// The tries a seal makes at its record while other changes land first.
const MARK_ATTEMPTS: usize = 4;

/// The buffers a record is first read in.
const FIRST_BUFFER_BYTES: usize = 64 << 10;

fn unavailable(why: &str) -> RestError {
    RestError::exception(
        503,
        // ALLOC: error path; one message.
        Exception::new("serverless_slot_unavailable_exception", why.to_owned()),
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
