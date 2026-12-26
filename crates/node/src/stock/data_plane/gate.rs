//! What stands between a stock member's writers and a shard's head: the
//! opener that opens only the primaries assigned here, so a write or read
//! that names any other shard (a replica's, or one closed while the
//! request was in flight) never takes its head; the lease's standing; and
//! who may be taken from.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::lease::DeadOutcome;
use oss_cluster::{LeaseClock, Membership};
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_writer::bulk::IndexInfo;

use super::bucket::Bucket;
use crate::writer::{GrowthGate, HeadOpener, OpenRefused, ShardOpener, WriterRole};

/// The primaries this member was assigned, by (index name, shard), with
/// the index UUID: the only shards its writer may take a head for. A write
/// or read that names any other shard (a replica's, or one closed while
/// the request was in flight) never opens it.
pub(super) type Primaries = Arc<Mutex<BTreeMap<(String, u32), String>>>;

/// The head opener, opening only the primaries assigned here.
pub(super) struct Gated {
    pub(super) inner: HeadOpener,
    pub(super) primaries: Primaries,
}

impl ShardOpener for Gated {
    fn open(&self, role: &WriterRole, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused> {
        let assigned = lock(&self.primaries)
            .get(&(index.name.clone(), shard))
            .is_some_and(|uuid| *uuid == index.uuid);
        if !assigned {
            return Err(OpenRefused::from(format!(
                "shard [{}][{shard}] is not a primary assigned to this node",
                index.name
            )));
        }
        self.inner.open(role, index, shard)
    }

    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) -> bool {
        self.inner.give_back(index, uuid, shard, term)
    }

    fn ephemeral_id(&self) -> Option<&str> {
        self.inner.ephemeral_id()
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the member named `name` is a node of `state`: a head's holder is
/// named by its member's `node.name`.
pub(super) fn listed(state: &ClusterState, name: &str) -> bool {
    state.nodes.nodes.iter().any(|(_, node)| node.name == name)
}

/// The shard number of `shard`.
pub(super) fn shard_number(shard: &ShardId) -> Result<u32, String> {
    u32::try_from(shard.id).map_err(|_| format!("shard number {} is negative", shard.id))
}

/// Tells `role` its lease stands only while the fence holds and the lease
/// has not run out by its own clock: a write refused then opens no
/// write-log epoch, so it writes no lease the fence has let lapse. Its
/// pipeline is the node's, as a serverless writer's: at depth 1 a group
/// holds its shard's slot lock across the log wait, so concurrent bulks to
/// one shard each wait a whole log window in turn.
pub(super) fn stand(role: &WriterRole, bucket: &Bucket, holding: Arc<AtomicBool>) {
    role.set_pipeline_depth(usize::try_from(bucket.config.write_pipeline_depth).unwrap_or(1));
    let membership = Arc::clone(&bucket.membership);
    let clock: Arc<dyn LeaseClock> = Arc::clone(&bucket.clock);
    role.set_lease_standing(Arc::new(move || {
        holding.load(Ordering::Acquire) && membership.self_valid_at(clock.now_millis())
    }));
}

/// Revokes the lease of `holder`, a member the applied state no longer
/// lists, even unexpired: its renewal then fails and it lets go, and a
/// takeover replays its log. Whether it can no longer renew. A renewal
/// that lands first wins, so a live member is never revoked over it.
pub(super) fn revoke_departed(membership: &Membership, holder: &str) -> bool {
    let lease = match membership.read(holder) {
        Ok(Some(lease)) => lease,
        Ok(None) => return true,
        Err(_) => return false,
    };
    matches!(
        membership.revoke_dead(holder, &lease.ephemeral_id),
        DeadOutcome::Revoked
            | DeadOutcome::Finished
            | DeadOutcome::Absent
            | DeadOutcome::Superseded
    )
}

/// `wait` from now, or now when that cannot be told.
pub(super) fn later(wait: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(wait).unwrap_or(now)
}

/// What [`super::writers::Writers::over`] takes beside its bucket: the
/// fence's holding flag, and the gate a write's new fields wait on (none
/// only in tests).
pub(crate) type Grown = (Arc<AtomicBool>, Option<Arc<dyn GrowthGate>>);

/// Gives `role` the growth gate before any shard opens, so every shard it
/// opens takes a new field only once the cluster's mapping names it.
///
/// # Errors
///
/// A growth set already: a member never grows its descriptors itself.
pub(super) fn gate_growth(
    role: &WriterRole,
    growth: Option<Arc<dyn GrowthGate>>,
) -> Result<(), String> {
    let Some(gate) = growth else {
        return Ok(());
    };
    if role.set_growth_gate(gate) {
        Ok(())
    } else {
        Err("the writer's mapping growth was set before the stock member's gate".to_owned())
    }
}
