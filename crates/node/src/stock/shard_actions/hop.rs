//! The wait of a shard hop (`bulk[s]`, `refresh[s]`, `flush[s]`) for this
//! node's settled state, when the hop finds no primary here.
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
//! The hop runs on a lane's thread (the write lane's, or the broadcast
//! lane's), not a shared transport worker, so a waiting hop never holds
//! back the publications that end its wait; it does hold one of the lane's
//! threads. The data plane settles a state once its shards are opened or
//! promoted, so the wait is that of one state reaching this node and its
//! copies opening.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::ReplicationHeader;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::super::data_plane::Settled;
use super::mapping_put::Stopping;
use super::settled_wait::Seen;
use super::write::primary;
use super::{Shards, refuse};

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
                return Err(refuse::unavailable(
                    shard,
                    format!(
                        "[{}][{}] failed to find primary as current cluster state with version [{}] is stale (expected at least [{routed}] Timeout: [{}ms]",
                        shard.index.name,
                        shard.id,
                        *seen,
                        waited.as_millis()
                    ),
                ));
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

/// The longest a shard request waits, for its primary or a write for its
/// mapping update, whatever its timeout says, and the wait of one with no
/// timeout: the bulk's default. A waiting request holds one of the write
/// lane's threads.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// When a shard request waiting gives up: its timeout from now, at most
/// [`MAX_WAIT`].
pub(super) fn deadline(timeout: &TimeValue) -> Instant {
    let nanos_per: u64 = match timeout.unit {
        0 => 1,
        1 => 1_000,
        2 => 1_000_000,
        3 => 1_000_000_000,
        4 => 60_000_000_000,
        5 => 3_600_000_000_000,
        _ => 86_400_000_000_000,
    };
    let wait = u64::try_from(timeout.duration).map_or(MAX_WAIT, |count| {
        Duration::from_nanos(count.saturating_mul(nanos_per)).min(MAX_WAIT)
    });
    let now = Instant::now();
    now.checked_add(wait).unwrap_or(now)
}

/// Returns once this node holds the primary of `shard`, waiting through
/// `hop` for a state as new as the one `header` was routed with when it
/// holds none: none held then is `NodeClosedException`, which the
/// coordinator retries on its next state. With no `hop` (tests), a copy
/// not held or not primary is refused at once, as a primary phase does.
///
/// # Errors
///
/// As above, and as [`Hop::settled`].
pub(super) fn primary_held(
    (shards, hop): (&dyn Shards, Option<&Hop>),
    shard: &ShardId,
    header: &ReplicationHeader,
    until: Instant,
) -> Result<(), RemoteException> {
    let Err(refused) = primary(shards, shard) else {
        return Ok(());
    };
    let Some(hop) = hop else {
        return Err(refused);
    };
    hop.settled(shard, header.routed_version, until)?;
    primary(shards, shard)
        .map(|_| ())
        .map_err(|_| closed(shard))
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
