//! The replica phases of a primary's writes, refreshes and flushes, taken
//! by a stock replica held here under the replica permit
//! (`replica_permit`): `indices:data/write/bulk[s][r]`
//! (`TransportShardBulkAction.performOnReplica` at 3.10.0),
//! `indices:admin/refresh[s][r]` and `indices:admin/flush[s][r]`.
//!
//! A bulk applies each item at the primary's sequence number, term and
//! version: an item the primary failed after giving it a sequence number is
//! a no-op at that number, one it failed before or answered as a no-op is
//! skipped. The translog is synced before the answer (`request`
//! durability), and a refresh policy other than none refreshes the copy,
//! which answers a `wait_for` as an immediate refresh would. A copy still
//! recovering applies the operations, as the primary sends them once it
//! tracks the copy, but leaves refreshes and flushes to its recovery.
//!
//! A primary-replica resync (`internal:index/seq_no/resync[r]`) comes from
//! a promoted primary, under a newer term the permit follows
//! (`TransportResyncReplicationAction.performOnReplica`): the primary's
//! auto-id timestamp taken, its operations applied, then the earlier
//! terms' operations above its trim point dropped from the translog.
//!
//! A primary fails the copy on any refusal of a bulk or resync, a shard
//! not held included (`WriteActionReplicasProxy`), and ignores a shard not
//! held on a refresh or flush.

use std::sync::Arc;

use oss_stock_engine::engine::Replicated;
use oss_stock_engine::seqno::{UNASSIGNED_PRIMARY_TERM, UNASSIGNED_SEQ_NO};
use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::item::DocWriteRequest;
use oss_stock_wire::bulk::request::{BulkItemRequest, BulkShardRequest};
use oss_stock_wire::bulk::{Concrete, RefreshPolicy, ReplicationHeader};
use oss_stock_wire::replication::actions::RESYNC_REPLICA;
use oss_stock_wire::replication::{ResyncReplicationRequest, read_concrete};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::super::shard_actions::broadcast::{FLUSH_REPLICA, REFRESH_REPLICA};
use super::super::shard_actions::refuse;
use super::replica_permit::{Asked, answer, failed, with_permit};
use super::shards::StockShards;
use super::slot::Slot;
use super::target_actions::local;

/// `DocWriteResponse.Result.NOOP`'s ordinal.
const RESULT_NOOP: u8 = 4;
/// More values than either of `IndicesOptions`' enums has.
const ENUM_SET_MAX: i32 = 16;

/// Which replica phase a handler takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Bulk,
    Refresh,
    Flush,
    Resync,
}

/// The handler of one replica phase.
struct Replica {
    shards: Arc<StockShards>,
    phase: Phase,
}

/// Adds the replica phases of writes, refreshes, flushes and resyncs,
/// answered from `shards`; in place of the bulk replica phase a member
/// holding no stock shards refuses.
pub(crate) fn add(handlers: &mut Handlers, shards: &Arc<StockShards>) {
    for (action, phase) in [
        (BULK_SHARD_REPLICA, Phase::Bulk),
        (REFRESH_REPLICA, Phase::Refresh),
        (FLUSH_REPLICA, Phase::Flush),
        (RESYNC_REPLICA, Phase::Resync),
    ] {
        handlers.insert(
            action.to_owned(),
            Arc::new(Replica {
                shards: Arc::clone(shards),
                phase,
            }),
        );
    }
}

/// What a replica phase carries beyond its permit.
enum Work {
    Bulk(BulkShardRequest),
    Refresh,
    Flush { force: bool },
    Resync(ResyncReplicationRequest),
}

/// `FlushRequest`'s `force`, after its broadcast fields (parent task,
/// indices, `IndicesOptions` as two enum sets) and before
/// `wait_if_ongoing`.
fn flush_force(input: &mut Input<'_>) -> Result<bool, oss_stock_wire::Error> {
    let what = "a shard flush";
    TaskId::read(input)?;
    // ALLOC: the index names a flush carries, bounded by the frame.
    input.string_array(what)?;
    for _ in 0..2 {
        let count = input.vint(what)?;
        if !(0..=ENUM_SET_MAX).contains(&count) {
            return Err(oss_stock_wire::Error::unsupported(
                what,
                // ALLOC: one message a refused request.
                format!("indices options holding {count} values"),
            ));
        }
        for _ in 0..count {
            input.vint(what)?;
        }
    }
    let force = input.bool(what)?;
    input.bool(what)?;
    Ok(force)
}

fn read(phase: Phase, message: &[u8]) -> Result<(Asked, Work), RemoteException> {
    let mut input = Input::new(message);
    let malformed = |e: oss_stock_wire::Error| refuse::malformed(&e);
    let read = match phase {
        Phase::Bulk => {
            let concrete = BulkShardRequest::read_replica(&mut input).map_err(malformed)?;
            split(concrete, |r| &r.header, Work::Bulk)
        }
        Phase::Refresh => {
            let concrete = read_concrete(&mut input, true, |i| ReplicationHeader::read(i, false))
                .map_err(malformed)?;
            split(concrete, |h| h, |_| Work::Refresh)
        }
        Phase::Flush => {
            let concrete = read_concrete(&mut input, true, |i| {
                let header = ReplicationHeader::read(i, false)?;
                Ok((header, flush_force(i)?))
            })
            .map_err(malformed)?;
            split(concrete, |(h, _)| h, |(_, force)| Work::Flush { force })
        }
        Phase::Resync => {
            let concrete = read_concrete(&mut input, true, ResyncReplicationRequest::read)
                .map_err(malformed)?;
            split(concrete, |r| &r.header, Work::Resync)
        }
    }?;
    input
        .finish("a replica phase")
        .map_err(|e| refuse::malformed(&oss_stock_wire::Error::from(e)))?;
    Ok(read)
}

/// The permit `concrete` asks for, and its work.
fn split<R>(
    concrete: Concrete<R>,
    header: impl FnOnce(&R) -> &ReplicationHeader,
    work: impl FnOnce(R) -> Work,
) -> Result<(Asked, Work), RemoteException> {
    let Concrete {
        target_allocation_id,
        primary_term,
        replica,
        request,
    } = concrete;
    let asked = Asked::of(
        Concrete {
            target_allocation_id,
            primary_term,
            replica,
            // ALLOC: the target, once a request.
            request: header(&request).target.clone(),
        },
        |target| target,
    )?;
    Ok((asked, work(request)))
}

/// What the primary did with `item`, to do again here: `None` when it
/// gave the item no sequence number or answered it as a no-op.
fn replicated<'a>(
    item: &'a BulkItemRequest,
    held_term: i64,
) -> Result<Option<Replicated<'a>>, String> {
    let Some(primary) = &item.primary_response else {
        // ALLOC: one message a refused request.
        return Err(format!("item [{}] carries no primary result", item.id));
    };
    if let Some(failure) = &primary.failure {
        if failure.seq_no == UNASSIGNED_SEQ_NO {
            return Ok(None);
        }
        // A primary on an older version names no term: the copy's.
        let primary_term = if failure.term == UNASSIGNED_PRIMARY_TERM {
            held_term
        } else {
            failure.term
        };
        return Ok(Some(Replicated::NoOp {
            seq_no: failure.seq_no,
            primary_term,
            reason: failure.cause.exception.message.as_deref().unwrap_or(""),
        }));
    }
    let Some(response) = &primary.response else {
        // ALLOC: one message a refused request.
        return Err(format!(
            "item [{}] carries an empty primary result",
            item.id
        ));
    };
    if response.result == RESULT_NOOP {
        return Ok(None);
    }
    match &item.request {
        DocWriteRequest::Index(index) => {
            if let Some(media) = index.content_type.as_ref().filter(|m| !m.contains("json")) {
                // ALLOC: one message a refused request.
                return Err(format!(
                    "[{}]: a {media} source is not taken on a Rust stock replica",
                    response.id
                ));
            }
            Ok(Some(Replicated::Index {
                id: &response.id,
                source: &index.source,
                routing: index.routing.as_deref(),
                seq_no: response.seq_no,
                primary_term: response.primary_term,
                version: response.version,
                auto_generated_id_timestamp: index.auto_generated_timestamp,
            }))
        }
        DocWriteRequest::Delete(delete) => Ok(Some(Replicated::Delete {
            id: &response.id,
            routing: delete.routing.as_deref(),
            seq_no: response.seq_no,
            primary_term: response.primary_term,
            version: response.version,
        })),
        // ALLOC: one message a refused request.
        DocWriteRequest::Update(_) => Err(format!(
            "Unexpected request operation type on replica: update [{}]",
            response.id
        )),
    }
}

/// Applies `request`'s items on the copy `held`, syncs its translog, and
/// refreshes an open copy when the request asks.
fn bulk(
    held: &mut Slot,
    shard: &ShardId,
    request: &BulkShardRequest,
) -> Result<(), RemoteException> {
    let applied = held
        .with_replica(|s| {
            let term = s.shard().primary_term();
            for item in request.items.iter().flatten() {
                let op = replicated(item, term)
                    .map_err(|why| refuse::on(refuse::illegal_state(why), shard))?;
                if let Some(op) = op {
                    s.apply(&op).map_err(|e| failed(&e, shard))?;
                }
            }
            s.sync().map_err(|e| failed(&e, shard))
        })
        .ok_or_else(|| refuse::not_held(shard))?;
    applied?;
    if request.refresh != RefreshPolicy::None {
        refresh(held, shard)?;
    }
    Ok(())
}

/// Applies a promoted primary's resync batch to the copy, open or
/// recovering, then syncs its translog.
fn resync(
    held: &mut Slot,
    shard: &ShardId,
    request: ResyncReplicationRequest,
) -> Result<(), RemoteException> {
    let refresh_after = request.refresh != RefreshPolicy::None;
    held.with_replica(|s| {
        s.update_max_unsafe_auto_id_timestamp(request.max_seen_auto_id_timestamp);
        for op in request.operations {
            s.apply_operation(&local(op))?;
        }
        if request.trim_above_seq_no != UNASSIGNED_SEQ_NO {
            s.trim_operations_of_previous_terms(request.trim_above_seq_no)?;
        }
        s.sync()
    })
    .ok_or_else(|| refuse::not_held(shard))?
    .map_err(|e| failed(&e, shard))?;
    if refresh_after {
        refresh(held, shard)?;
    }
    Ok(())
}

/// Refreshes the copy when it is open; a recovering copy refreshes when
/// its recovery finishes.
fn refresh(held: &mut Slot, shard: &ShardId) -> Result<(), RemoteException> {
    match held.with(|s| s.refresh()) {
        Some(Err(e)) => Err(failed(&e, shard)),
        Some(Ok(())) | None => Ok(()),
    }
}

/// Flushes the copy when it is open; a recovering copy commits when its
/// recovery finishes, and syncs its translog meanwhile.
fn flush(held: &mut Slot, shard: &ShardId, force: bool) -> Result<(), RemoteException> {
    let done = match held.with(|s| s.flush(force)) {
        Some(done) => done,
        None => held
            .with_replica(|s| s.sync())
            .ok_or_else(|| refuse::not_held(shard))?,
    };
    done.map_err(|e| failed(&e, shard))
}

impl Handler for Replica {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let (asked, work) = read(self.phase, request.message)?;
        let shard = &asked.shard;
        let answer = with_permit(&self.shards, &asked, |held| {
            match work {
                Work::Bulk(request) => bulk(held, shard, &request)?,
                Work::Refresh => refresh(held, shard)?,
                Work::Flush { force } => flush(held, shard, force)?,
                Work::Resync(request) => resync(held, shard, request)?,
            }
            answer(held, shard)
        })?;
        answer.write(out).map_err(|e| refuse::malformed(&e))
    }
}
