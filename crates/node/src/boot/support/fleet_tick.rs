//! What the renewal thread does for the fleet's sake: the load a lease
//! says, and the shards handed off after a refresh.

use std::sync::Arc;

use oss_cluster::LeaseClock;
use oss_cluster::lease::Membership;

use super::ramp_feed::RampFeed;
use crate::boot::NodeConfig;

/// What the renewal thread does for the fleet's sake: reports the node's
/// load in the lease it renews, and hands idle shards off after a refresh.
pub(in crate::boot) struct FleetTick {
    role: Arc<crate::writer::WriterRole>,
    load: Arc<crate::writer::LoadReport>,
    clock: Arc<dyn LeaseClock>,
    ttl_millis: i64,
    node_id: String,
    ramp: Option<RampFeed>,
}

impl FleetTick {
    pub(in crate::boot) fn new(
        role: &Arc<crate::writer::WriterRole>,
        load: Arc<crate::writer::LoadReport>,
        clock: &Arc<dyn LeaseClock>,
        config: &NodeConfig,
    ) -> Self {
        Self {
            role: Arc::clone(role),
            load,
            clock: Arc::clone(clock),
            ttl_millis: config.lease_ttl_millis,
            // ALLOC: one id, once a node.
            node_id: config.node_id.clone(),
            ramp: None,
        }
    }

    /// Lets the node judge its own slow start (see `ramp_feed`).
    pub(in crate::boot) fn with_ramp(
        mut self,
        readiness: &Arc<crate::lifecycle::Readiness>,
        ledger: Option<&Arc<oss_blob::usage::Ledger>>,
    ) -> Self {
        self.ramp = RampFeed::new(readiness, ledger);
        self
    }

    /// Before a renewal: the load the lease is about to say.
    pub(in crate::boot) fn renewing(&self) {
        let stats = self.role.shard_cap_stats();
        self.load.set(stats.held, stats.max);
        let short = self.role.copy_gates().and_then(|g| g.lease_short());
        self.load.copies().set(short);
        if let Some(feed) = &self.ramp {
            feed.renewing();
        }
    }

    /// After a refresh: hands idle shards to a member with room, and busy
    /// shards to the node placement names once it has been a member for a
    /// lease lifetime, each when set; while this node drains, its shards on
    /// node disks to the node placement names.
    pub(in crate::boot) fn refreshed(&self, membership: &Membership) {
        let members = membership.current();
        let now = self.clock.now_millis();
        self.role
            .hand_off(&members, now, self.ttl_millis, &self.node_id);
        self.role
            .hand_back(&members, now, self.ttl_millis, &self.node_id);
        self.role
            .hand_over_draining(&members, now, self.ttl_millis, &self.node_id);
    }
}
