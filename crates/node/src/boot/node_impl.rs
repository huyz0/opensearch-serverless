//! What a running [`Node`] answers and how it stops.

use super::*;

/// A node running: dropping it stops its servers and renewal and releases its lease.
pub struct Node {
    pub(super) branch_mount: Option<Arc<oss_blob::branch::BranchStore>>,
    pub(super) edge: edge::Front,
    pub(super) running: Option<Running>,
    pub(super) transport: Option<TransportServer>,
    pub(super) renewal: Option<Renewal>,
    pub(super) dead_logs: Option<Renewal>,
    pub(super) orphan_sweep: Option<OrphanTimer>,
    pub(super) pack_collect: Option<Renewal>,
    /// The loops that run due scheduled work, dropped in order.
    pub(super) loops: Vec<Renewal>,
    pub(super) provider_loop: Option<Renewal>,
    /// This node's state replica when it started before the lease was read
    /// (the leases on the group): it outlives the lease's release.
    pub(super) early_state: Option<Renewal>,
    pub(super) following: Option<follow::Following>,
    pub(super) hooks: Option<(oss_meta::ChangeHookGuard, oss_meta::PluginStateGuard)>,
    pub(super) membership: Arc<Membership>,
    pub(super) farewell: join::Farewell,
    pub(super) node_id: String,
    /// This process's ephemeral id, which a signed call to it names.
    pub(super) ephemeral: String,
    /// Whether dropping the node leaves its lease to lapse, as a kill does.
    pub(super) crashed: bool,
    /// The node's readiness, which a stop drains before it retires.
    pub(super) readiness: Arc<crate::lifecycle::Readiness>,
    /// The plugins' event bus, told `node.stopping` when a stop drains.
    pub(super) events: crate::lifecycle_bus::Bus,
    /// The page cache, when its disk tier is kept: the process saves it
    /// after the node retired.
    pub(super) kept_cache: Option<super::KeptCache>,
}

impl Node {
    /// The page cache to save once this node has retired, when its disk
    /// tier is kept (`serverless.node.page_cache_keep`).
    pub fn kept_cache(&self) -> Option<super::KeptCache> {
        self.kept_cache.clone()
    }

    /// Stops the node as a killed process stops: its servers and its
    /// renewal end, and its lease is not released, so it lapses in one
    /// lifetime and the other nodes see it die.
    pub fn crash(mut self) {
        self.crashed = true;
    }

    /// The address the node's HTTP server listens on.
    pub fn addr(&self) -> std::net::SocketAddr {
        self.running.as_ref().map_or_else(
            || std::net::SocketAddr::from(([0, 0, 0, 0], 0)),
            Running::addr,
        )
    }

    /// Whether the tail overlay is on: writers push to this node's reader
    /// side and its searches see what they pushed.
    pub fn tail_on(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.tail().is_some())
    }

    /// How the node's write-log committer forms windows: the window it was
    /// booted with and its PUT-rate interval; `None` on a node without a
    /// writer.
    pub fn log_config(&self) -> Option<oss_writer::log::CommitterConfig> {
        self.running.as_ref().map(|r| r.role.log_config())
    }

    /// The refresh visibility the node is in, which follows the cluster
    /// register; `None` while the tail overlay is off.
    pub fn refresh_visibility(&self) -> Option<crate::writer::RefreshVisibility> {
        self.following.as_ref().and_then(follow::Following::mode)
    }

    /// The checkpoint age the node stages commits for, which follows the
    /// cluster register; `None` on a node not staging or not running.
    pub fn checkpoint_age(&self) -> Option<std::time::Duration> {
        self.running
            .as_ref()
            .and_then(|r| r.role.checkpoint_age())
            .map(|age| age.get())
    }

    /// How many follower shards this node's janitor sweeps for their
    /// follows; 0 on a node not running.
    pub fn followed_shards(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |r| r.role.followed_shards().len())
    }

    /// The reads of a leader bucket this node's follows made themselves
    /// after asking its poller: while it was reading the bucket, and for
    /// any other reason; none on a node not running.
    pub fn leader_poll_fallbacks(&self) -> (u64, u64) {
        self.running
            .as_ref()
            .map_or((0, 0), |r| r.role.migration_nudges().leader_fallbacks())
    }

    /// The window a write forwarded to a gone owner waits for the next one,
    /// which follows the cluster register; `None` on a node not running.
    pub fn write_hold(&self) -> Option<std::time::Duration> {
        self.running.as_ref().map(|r| r.role.hold_window())
    }

    /// The local copies' rates in force, reader's and holder's, which
    /// follow the cluster register; `None` on a node keeping no copies.
    #[cfg(all(feature = "reader", feature = "coordinator"))]
    pub fn copy_rates(&self) -> Option<(Option<u64>, u64)> {
        let running = self.running.as_ref()?;
        running.search.local_copies().map(|c| c.rates())
    }

    /// What the local copies did since start; `None` on a node keeping no
    /// copies.
    #[cfg(all(feature = "reader", feature = "coordinator"))]
    pub fn copy_stats(&self) -> Option<crate::local_copy::Stats> {
        let running = self.running.as_ref()?;
        running.search.local_copies().map(|c| c.stats())
    }

    /// Whether the node's searches prune cold shards, by the cluster
    /// register it follows; `None` on a node not running.
    #[cfg(all(feature = "reader", feature = "coordinator"))]
    pub fn search_prunes(&self) -> Option<bool> {
        self.running.as_ref().map(|r| r.search.prune_enabled())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // Groups held for a takeover give up before the listeners go.
        #[cfg(all(feature = "reader", feature = "writer"))]
        if let Some(r) = self.running.as_ref() {
            r.role.stop_hold();
        }
        self.edge.stop();
        // The renewal stops first, so it cannot write the lease back.
        drop(self.renewal.take());
        drop(self.dead_logs.take());
        drop(self.orphan_sweep.take());
        drop(self.pack_collect.take());
        self.loops.clear();
        drop(self.provider_loop.take());
        drop(self.following.take());
        // With the leases on the group the release needs the group, which
        // may need this node's replica and server: it goes first.
        let early = self.early_state.take();
        if early.is_some() && !self.crashed {
            let _ = self.membership.release(&self.node_id);
        }
        drop(self.running.take());
        drop(self.transport.take());
        // After the server: a request in flight still finds its plugin state.
        drop(self.hooks.take());
        // Best effort: an unreleased lease lapses in one lifetime.
        if early.is_none() && !self.crashed {
            let _ = self.membership.release(&self.node_id);
        }
        drop(early);
        if let Some(child) = self.branch_mount.take() {
            child.drain_session();
        }
    }
}
