//! What a running [`Node`] answers and how it stops.

use super::*;

impl Node {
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
        drop(self.change_hook.take());
        drop(self.running.take());
        drop(self.transport.take());
        // Best effort: an unreleased lease lapses in one lifetime.
        if !self.crashed {
            let _ = self.membership.release(&self.node_id);
        }
    }
}
