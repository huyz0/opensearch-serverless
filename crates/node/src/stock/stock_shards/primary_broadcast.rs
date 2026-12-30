//! A stock primary held here sending a refresh or flush it took to the
//! other copies of its replication group, as Java's
//! `TransportShardRefreshAction` and `TransportShardFlushAction` do through
//! `ReplicationOperation`: the shard request, wrapped for each copy with the
//! primary's term, global checkpoint and max sequence number, goes to every
//! tracked copy. Each copy's answer moves the primary's global checkpoint.
//! A copy that fails stays as it is (the base `ReplicasProxy` fails no copy
//! of a request that writes nothing) and is counted a failure unless it is
//! a shard not available. A copy is waited for at most thirty seconds, as
//! the request holds one of the few threads of the refresh and flush lane
//! while it waits.

use std::time::Duration;

use oss_stock_wire::bulk::{Concrete, ReplicaCheckpoints, ShardInfo};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::stream::Output;

use super::super::shard_actions::broadcast::{FLUSH_REPLICA, REFRESH_REPLICA};
use super::super::shard_actions::refuse;
use super::super::shard_actions::replicate::Broadcast;
use super::shards::{StockShards, lock};

/// The largest replica phase written: the transport's frame bound, which
/// the shard request already met.
const MAX_FRAME: usize = oss_transport::server::DEFAULT_MAX_FRAME_BYTES;
/// How long a copy's refresh or flush is waited for: a copy that has not
/// answered by then is counted a failure, and left as it is.
const COPY_DEADLINE: Duration = Duration::from_secs(30);

impl StockShards {
    /// Flushes a primary of `shard` held here when `asked` is a flush,
    /// then sends `request` to its other copies; the copies reached, or
    /// `None` when no stock primary of `shard` is held here.
    pub(super) fn broadcast_to_copies(
        &self,
        shard: &ShardId,
        asked: Broadcast,
        request: &[u8],
    ) -> Result<Option<ShardInfo>, RemoteException> {
        let Some(slot) = self.slot(shard) else {
            return Ok(None);
        };
        let mut flushed = false;
        if let Broadcast::Flush { force } = asked {
            let mut held = lock(&slot);
            match held.with_primary(|engine, _| engine.flush(force)) {
                None => return Ok(None),
                // ALLOC: one message a failed flush.
                Some(Err(e)) => {
                    if held.with(|s| s.failure().is_some()).unwrap_or(false) {
                        self.lose((shard, &slot), held, &e.to_string());
                    }
                    return Err(refuse::on(
                        refuse::illegal_state(format!("the primary failed its flush: {e}")),
                        shard,
                    ));
                }
                Some(Ok(())) => flushed = true,
            }
        }
        drop(slot);
        let state = self.recoveries.committed.get();
        let Some(plan) = self.plan(shard, state.as_deref()) else {
            if flushed {
                // Closed or no longer the primary since its flush: its
                // copies were not asked, which one copy would hide.
                return Err(refuse::unavailable(
                    shard,
                    "the primary was closed before its flush reached its copies",
                ));
            }
            return Ok(None);
        };
        let action = match asked {
            Broadcast::Refresh => REFRESH_REPLICA,
            Broadcast::Flush { .. } => FLUSH_REPLICA,
        };
        let mut phase = Concrete {
            target_allocation_id: String::new(),
            primary_term: plan.term,
            replica: Some(ReplicaCheckpoints {
                global_checkpoint: plan.global_checkpoint,
                max_seq_no_of_updates_or_deletes: plan.max_seq_no,
            }),
            request,
        };
        // ALLOC: one replica phase a copy, each bounded as MAX_FRAME says.
        let mut bodies = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            phase.target_allocation_id.clone_from(&target.allocation_id);
            let mut body = Vec::new();
            phase
                .write(&mut Output::new(&mut body, MAX_FRAME), |request, out| {
                    out.bytes(request).map_err(oss_stock_wire::Error::from)
                })
                .map_err(|e| refuse::malformed(&e))?;
            bodies.push(body);
        }
        let answers = self.send_all((shard, action, COPY_DEADLINE), &plan.targets, &bodies);
        drop(bodies);
        self.settle((shard, &plan), answers, None).map(Some)
    }
}
