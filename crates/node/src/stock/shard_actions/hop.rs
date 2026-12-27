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
//! A hop that would wait is parked (`park`, spec AC-2d) and holds no
//! thread; one that cannot be parked waits on its lane's thread (the write
//! lane's, or the broadcast lane's), not a shared transport worker, so a
//! waiting hop never holds back the publications that end its wait. The data plane settles a state once its shards are opened or
//! promoted, so the wait is that of one state reaching this node and its
//! copies opening.

use std::cell::Cell;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::ReplicationHeader;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Request};

use super::super::data_plane::Settled;
use super::mapping_put::Stopping;
use super::park::{Bounds, Park, Wait};
use super::settled_wait::Seen;
use super::write::primary;
use super::{Shards, refuse};

/// How often a waiting hop looks at whether the node is stopping.
const STOP_POLL: Duration = Duration::from_millis(100);

/// What a hop waits on: the states this node settles.
pub(crate) struct Hop {
    seen: Arc<Seen>,
    stopping: Stopping,
    park: Arc<Park>,
}

impl Hop {
    /// A hop told of each state `settled` settles, ended once `stopping`
    /// says the node is stopping. It subscribes once, for the node's life.
    pub(crate) fn new(settled: &Settled, stopping: Stopping) -> Self {
        Self::bounded(settled, stopping, Bounds::default())
    }

    /// As [`Hop::new`], parking at most `bounds`.
    pub(super) fn bounded(settled: &Settled, stopping: Stopping, bounds: Bounds) -> Self {
        let seen = Arc::new(Seen::new(-1));
        let park = Arc::new(Park::new(Arc::clone(&seen), Arc::clone(&stopping), bounds));
        let (told, woken) = (Arc::clone(&seen), Arc::clone(&park));
        let now = settled.subscribe(Arc::new(move |version| {
            told.note(version);
            woken.notify();
        }));
        seen.note(now);
        Self {
            seen,
            stopping,
            park,
        }
    }

    /// Hops parked, due or being served.
    #[cfg(test)]
    pub(super) fn parked(&self) -> usize {
        self.park.held()
    }

    /// Parks the hop `request` for `shard` when it would wait: no primary
    /// held here, its state not settled yet, and room to park it; `handler`
    /// serves it once due. True when parked: its answer is then sent later.
    pub(super) fn park(
        &self,
        (shards, shard, header, until): (&dyn Shards, &ShardId, &ReplicationHeader, Instant),
        request: &Request<'_>,
        defer: &mut Defer<'_>,
        handler: impl FnOnce() -> Arc<dyn Handler>,
    ) -> bool {
        if primary(shards, shard).is_ok() {
            return false;
        }
        let wait = Wait {
            shard,
            routed: header.routed_version,
            until,
        };
        self.park.park(&wait, request, defer, handler)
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
                    &format!(
                        "failed to find primary as current cluster state with version [{}] is stale (expected at least [{routed}] Timeout: [{}ms]",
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

thread_local! {
    /// The deadline of the parked hop this thread serves, if it serves one.
    static RESUMED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Runs `serve` as a parked hop due by `until`: its deadlines are no later
/// than the one it parked with. Only a resume thread serves one.
pub(super) fn resumed<T>(until: Instant, serve: impl FnOnce() -> T) -> T {
    /// Clears the deadline when `serve` ends, a panic included.
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            RESUMED.with(|resumed| resumed.set(None));
        }
    }
    RESUMED.with(|resumed| resumed.set(Some(until)));
    let _clear = Clear;
    serve()
}

/// When a shard request waiting gives up: its timeout from now, at most
/// [`MAX_WAIT`], and no later than a resumed hop's own.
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
    let until = now.checked_add(wait).unwrap_or(now);
    RESUMED
        .with(Cell::get)
        .map_or(until, |resumed| until.min(resumed))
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
