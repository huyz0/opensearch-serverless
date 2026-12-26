//! The wait of a shard bulk's reroute hop (`bulk[s]`) for this node's
//! settled state, when the hop finds no primary here.
//!
//! A Java coordinator routes a shard bulk to the node its cluster state
//! names as the primary's, and says which state version it routed with. A
//! Java node that holds the primary acts at once; one whose own state is
//! older waits for a newer one before it acts (`ReroutePhase`), and the
//! coordinator retries a hop only on a closed node or a failed connection.
//! So this node, holding no primary, waits until its data plane has
//! settled a state at least as new as the one the request was routed with:
//! by then a primary the state moved here is open. The wait ends at the
//! request's timeout, as Java's observer does, with
//! `UnavailableShardsException`; a node stopping ends it with
//! `NodeClosedException`, which the coordinator retries.
//!
//! The hop runs on the write lane's thread, not a shared transport worker,
//! so a waiting hop never holds back the publications that end its wait;
//! it does hold one of the lane's threads. The data plane settles a state
//! once its shards are opened or promoted, so the wait is that of one
//! state reaching this node and its copies opening.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::super::data_plane::Settled;
use super::mapping_put::Stopping;
use super::refuse;
use super::settled_wait::Seen;

/// How often a waiting hop looks at whether the node is stopping.
const STOP_POLL: Duration = Duration::from_millis(100);

/// What a hop waits on: the states this node settles.
pub(crate) struct Hop {
    seen: Arc<Seen>,
    stopping: Stopping,
}

impl Hop {
    /// A hop told of each state `settled` settles, ended once `stopping`
    /// says the node is stopping. It subscribes once, for the node's life.
    pub(crate) fn new(settled: &Settled, stopping: Stopping) -> Self {
        let seen = Arc::new(Seen::new(-1));
        let told = Arc::clone(&seen);
        let now = settled.subscribe(Arc::new(move |version| told.note(version)));
        seen.note(now);
        Self { seen, stopping }
    }

    /// Returns once this node has settled a state of at least `routed`,
    /// the version a request for `shard` was routed with.
    ///
    /// # Errors
    ///
    /// `NodeClosedException` when the node is stopping, and
    /// `UnavailableShardsException` when `until` passed first.
    pub(crate) fn settled(
        &self,
        shard: &ShardId,
        routed: i64,
        until: Instant,
    ) -> Result<(), RemoteException> {
        let started = Instant::now();
        let mut seen = self.seen.lock();
        while *seen < routed {
            let waited = started.elapsed();
            if (self.stopping)() {
                return Err(closed(shard));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // ALLOC: one message a hop that timed out.
                return Err(refuse::unavailable(format!(
                    "[{}][{}] failed to find primary as current cluster state with version [{}] is stale (expected at least [{routed}] Timeout: [{}ms]",
                    shard.index.name,
                    shard.id,
                    *seen,
                    waited.as_millis()
                )));
            }
            seen = self
                .seen
                .newer
                .wait_timeout(seen, left.min(STOP_POLL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(())
    }
}

/// `NodeClosedException` for a hop this node cannot act on now: the
/// coordinator retries it once its state changes, with the primary
/// wherever that state puts it.
pub(crate) fn closed(shard: &ShardId) -> RemoteException {
    // ALLOC: one message a refused hop.
    refuse::retry_after_next_state(format!(
        "this node holds no primary of [{}][{}] in the state it settled; retry on the next state",
        shard.index.name, shard.id
    ))
}
