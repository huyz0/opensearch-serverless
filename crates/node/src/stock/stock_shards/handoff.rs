//! A primary's relocation target taking its source's primary context
//! (`internal:index/shard/recovery/handoff_primary_context`, handled by
//! `RecoveryTarget.handoffPrimaryContext` at 3.10.0). The source sends it
//! once the target's recovery is finalized and before it answers the
//! target's `start_recovery`, while it holds every operation permit.
//!
//! The copy's group is activated from the context
//! (`activateWithPrimaryContext`), its tracker re-applying the last state
//! this member applied. Its engine stays with its recovery: the copy takes
//! no primary work until the recovery finishes and the data plane opens
//! it, and none is routed to it before the manager starts it, since a
//! relocated Java source refuses primary work rather than delegate it. A
//! recovery that then fails is not tried again (`recovery.rs`).

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_stock_cluster_state::routing::shard::ShardRouting;
use oss_stock_cluster_state::wire::read_list;
use oss_stock_engine::seqno::{CheckpointState, PrimaryContext};
use oss_stock_wire::recovery::HandoffPrimaryContextRequest;
use oss_stock_wire::recovery::actions::HANDOFF_PRIMARY_CONTEXT;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::shard_actions::refuse;
use super::primary_group::{Group, table_routing};
use super::shards::{StockShards, lock};

const WHAT: &str = "a handed-off primary context";

/// Adds the handoff handler over `shards`.
pub(super) fn add(handlers: &mut Handlers, shards: &Arc<StockShards>) {
    handlers.insert(
        HANDOFF_PRIMARY_CONTEXT.to_owned(),
        Arc::new(Handoff {
            shards: Arc::clone(shards),
        }),
    );
}

struct Handoff {
    shards: Arc<StockShards>,
}

/// `IndexShardRoutingTable.Builder.readFrom`: the index, the shard number,
/// then each copy in its thin form.
fn routing(input: &mut Input<'_>) -> Result<Vec<ShardRouting>, oss_stock_wire::Error> {
    let state = |e: oss_stock_cluster_state::StateError| {
        // ALLOC: one message a refused request.
        oss_stock_wire::Error::unsupported(WHAT, e.to_string())
    };
    input.string(WHAT)?;
    input.string(WHAT)?;
    input.vint(WHAT)?;
    // A copy is at least two absent strings, two booleans, a state and two absences.
    read_list(input, 7, WHAT, ShardRouting::read).map_err(state)
}

impl Handler for Handoff {
    fn handle(&self, request: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = HandoffPrimaryContextRequest::read(&mut Input::new(request.message), routing)
            .map_err(|e| refuse::malformed(&e))?;
        let shard = &asked.shard;
        let state = self
            .shards
            .recoveries
            .committed
            .get()
            .ok_or_else(|| refuse::not_held(shard))?;
        let slot = self
            .shards
            .slot(shard)
            .ok_or_else(|| refuse::not_held(shard))?;
        let mut held = lock(&slot);
        if !held
            .job
            .as_ref()
            .is_some_and(|job| job.recovery_id == asked.recovery_id && job.primary_relocation)
        {
            return Err(refuse::not_held(shard));
        }
        if held.group.is_some() {
            // Sent again after a lost answer: taken already.
            return Ok(());
        }
        // ALLOC: the context's checkpoints, one entry a tracked copy, once
        // a relocation handed off.
        let context = PrimaryContext {
            cluster_state_version: asked.context.cluster_state_version,
            checkpoints: asked
                .context
                .checkpoints
                .into_iter()
                .map(|(id, c)| {
                    let state = CheckpointState {
                        local_checkpoint: c.local_checkpoint,
                        global_checkpoint: c.global_checkpoint,
                        in_sync: c.in_sync,
                        tracked: c.tracked,
                        replicated: c.replicated,
                    };
                    (id, state)
                })
                .collect::<BTreeMap<_, _>>(),
            routing: table_routing(&asked.context.routing),
        };
        let own = held.allocation_id.clone();
        // ALLOC: the copy's leases, once a relocation handed off.
        let leases = held.leases.current().clone();
        let group = held
            .with_replica(|engine| Group::handed((&own, leases), engine, (&state, shard), context))
            .ok_or_else(|| refuse::not_held(shard))?
            .map_err(|why| refuse::on(refuse::illegal_state(why), shard))?;
        held.group = Some(group);
        oss_obs::info!(
            "stock relocation target took its primary context",
            index = shard.index.name.as_str(),
            shard = shard.id
        );
        Ok(())
    }
}
