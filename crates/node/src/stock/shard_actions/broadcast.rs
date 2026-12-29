//! `indices:admin/refresh[s]` and `indices:admin/flush[s]`: the shard
//! requests a refresh or flush broadcast sends, through the coordinator's
//! reroute phase, to the node holding each primary.
//!
//! A refresh asks the engines to make the shard's acknowledged writes
//! searchable. A flush asks nothing of them: the serverless writer makes
//! every write durable in the bucket (or its quorum log) before it is
//! acknowledged, which is what a stock flush's Lucene commit gives a Java
//! shard. Replica copies read the primary's writes from the bucket, so each
//! answer says one copy, one successful, as a bulk's does. A stock primary
//! held here flushes itself, and sends either to its other copies
//! (`replicate::Replicate::broadcast`), its answer counting them. A hop that finds
//! no primary here waits for the state it was routed with, as a bulk's
//! does: parked, or on its lane's thread when it cannot be.

use std::sync::Arc;

use oss_stock_wire::bulk::{ReplicationHeader, Target};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::hop::{self, Hop};
use super::replicate::{Broadcast, Replicate};
use super::write::one_copy;
use super::{Shards, refuse};

/// `RefreshAction.NAME` + `[s]`: `TransportShardRefreshAction`'s hop.
pub(crate) const REFRESH_SHARD: &str = "indices:admin/refresh[s]";
/// `FlushAction.NAME` + `[s]`: `TransportShardFlushAction`'s hop.
pub(crate) const FLUSH_SHARD: &str = "indices:admin/flush[s]";
/// `TransportShardRefreshAction`'s replica phase, which a stock replica
/// held here takes.
pub(crate) const REFRESH_REPLICA: &str = "indices:admin/refresh[s][r]";
/// `TransportShardFlushAction`'s replica phase, which a stock replica held
/// here takes.
pub(crate) const FLUSH_REPLICA: &str = "indices:admin/flush[s][r]";

/// More values than either of `IndicesOptions`' enums has.
const ENUM_SET_MAX: i32 = 16;

/// Reads a `BroadcastRequest`'s fields, to check a request is whole: its
/// parent task, its indices, and `IndicesOptions` as two enum sets, each
/// written as its size and each value's ordinal.
pub(super) fn broadcast_request(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<(), RemoteException> {
    let malformed = |e| refuse::malformed(&oss_stock_wire::Error::from(e));
    TaskId::read(input).map_err(malformed)?;
    // ALLOC: the index names a broadcast request carries, bounded by the
    // frame.
    input.string_array(what).map_err(malformed)?;
    for _ in 0..2 {
        let count = input.vint(what).map_err(malformed)?;
        if !(0..=ENUM_SET_MAX).contains(&count) {
            // ALLOC: one message per refused request.
            return Err(refuse::unsupported(format!(
                "{what} whose indices options hold {count} values"
            )));
        }
        for _ in 0..count {
            input.vint(what).map_err(malformed)?;
        }
    }
    Ok(())
}

/// Reads a refresh's `BasicReplicationRequest`, or a flush's
/// `ShardFlushRequest` when `flush`: the replication fields, then a
/// flush's `FlushRequest`, of which only `force` is kept: a flush waits
/// for one under way whatever `wait_if_ongoing` says, as the copy's lock
/// serialises them, and a force flush that would not wait is refused.
fn shard_of(
    message: &[u8],
    flush: bool,
) -> Result<(ShardId, ReplicationHeader, Broadcast), RemoteException> {
    let what = if flush {
        "a shard flush"
    } else {
        "a shard refresh"
    };
    let malformed = |e| refuse::malformed(&oss_stock_wire::Error::from(e));
    let mut input = Input::new(message);
    let header = ReplicationHeader::read(&mut input, false).map_err(|e| refuse::malformed(&e))?;
    let mut asked = Broadcast::Refresh;
    if flush {
        // `FlushRequest` is a whole request of its own: a broadcast
        // request's fields, then `force` and `wait_if_ongoing`.
        broadcast_request(&mut input, what)?;
        let force = input.bool(what).map_err(malformed)?;
        let wait_if_ongoing = input.bool(what).map_err(malformed)?;
        if force && !wait_if_ongoing {
            // As Java's `InternalEngine.flush` refuses it.
            return Err(refuse::unsupported(
                "wait_if_ongoing must be true for a force flush: wait_if_ongoing [false] force [true]"
                    .to_owned(),
            ));
        }
        asked = Broadcast::Flush { force };
    }
    input.finish(what).map_err(malformed)?;
    match &header.target {
        Target::Full {
            shard: Some(shard), ..
        } => Ok((shard.clone(), header, asked)),
        // ALLOC: one message per refused request.
        _ => Err(refuse::unsupported(format!("{what} that names no shard"))),
    }
}

/// What a refresh or flush hop waits on and acts with: the shards held,
/// the hop's wait, what sends it to a stock primary's other copies, and
/// whether it is a flush.
type Waits<'a> = (
    &'a dyn Shards,
    Option<&'a Hop>,
    Option<&'a dyn Replicate>,
    bool,
);

/// Serves a refresh or flush hop (a flush when `flush`) for `this`: parks
/// it while it waits when `defer` is given, then acts on the primary held
/// with `act`, sends it to a stock primary's other copies, and answers the
/// copies it reached, one when the primary has none of its own.
fn serve<H: Handler + Clone + 'static>(
    this: &H,
    (shards, hop, replicate, flush): Waits<'_>,
    (request, out, defer): (&Request<'_>, &mut Output<'_>, Option<&mut Defer<'_>>),
    act: impl FnOnce(&ShardId) -> Result<(), RemoteException>,
) -> Result<(), RemoteException> {
    let (shard, header, asked) = shard_of(request.message, flush)?;
    let until = hop::deadline(&header.timeout);
    if let (Some(hop), Some(defer)) = (hop, defer)
        && hop.park((shards, &shard, &header, until), request, defer, || {
            Arc::new(this.clone())
        })
    {
        return Ok(());
    }
    hop::primary_held((shards, hop), &shard, &header, until)?;
    // Held from the primary phase until the copies answered.
    let _permit = replicate.map(|r| r.permit(&shard)).transpose()?;
    act(&shard)?;
    let reached = match replicate {
        Some(replicate) => replicate.broadcast(&shard, asked, request.message)?,
        None => None,
    };
    reached
        .unwrap_or_else(one_copy)
        .write(out)
        .map_err(|e| refuse::malformed(&e))
}

/// The `refresh[s]` handler.
#[derive(Clone)]
pub(super) struct Refresh {
    shards: Arc<dyn Shards>,
    hop: Option<Arc<Hop>>,
    replicate: Option<Arc<dyn Replicate>>,
}

impl Refresh {
    pub(super) fn new(
        shards: Arc<dyn Shards>,
        hop: Option<Arc<Hop>>,
        replicate: Option<Arc<dyn Replicate>>,
    ) -> Self {
        Self {
            shards,
            hop,
            replicate,
        }
    }

    fn serve(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        defer: Option<&mut Defer<'_>>,
    ) -> Result<(), RemoteException> {
        let waits = (
            self.shards.as_ref(),
            self.hop.as_deref(),
            self.replicate.as_deref(),
            false,
        );
        serve(self, waits, (request, out, defer), |shard| {
            self.shards.refresh(shard)
        })
    }
}

impl Handler for Refresh {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.serve(request, out, None)
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        self.serve(request, out, Some(&mut defer))
    }
}

/// The `flush[s]` handler.
#[derive(Clone)]
pub(super) struct Flush {
    shards: Arc<dyn Shards>,
    hop: Option<Arc<Hop>>,
    replicate: Option<Arc<dyn Replicate>>,
}

impl Flush {
    pub(super) fn new(
        shards: Arc<dyn Shards>,
        hop: Option<Arc<Hop>>,
        replicate: Option<Arc<dyn Replicate>>,
    ) -> Self {
        Self {
            shards,
            hop,
            replicate,
        }
    }

    fn serve(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        defer: Option<&mut Defer<'_>>,
    ) -> Result<(), RemoteException> {
        let waits = (
            self.shards.as_ref(),
            self.hop.as_deref(),
            self.replicate.as_deref(),
            true,
        );
        serve(self, waits, (request, out, defer), |_| Ok(()))
    }
}

impl Handler for Flush {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.serve(request, out, None)
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        self.serve(request, out, Some(&mut defer))
    }
}
