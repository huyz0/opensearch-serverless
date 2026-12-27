//! The thread that keeps the node's lease alive and its view of the fleet
//! fresh.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The longest the lease thread waits between ticks.
const MAX_TICK: Duration = Duration::from_secs(5);

/// When the lease thread renews the node's lease (a PUT) and when it reads
/// the fleet's leases again (GETs): each on its own period, the thread
/// ticking as often as the shorter.
pub(crate) struct Cadence {
    renew_every: Duration,
    refresh_every: Duration,
    /// The last renewal due by its period: the phase renewals keep.
    renewed: Instant,
    /// The last renewal of any kind, which a retry is spaced from.
    tried: Instant,
    refreshed: Instant,
}

impl Cadence {
    /// A cadence starting at `now`.
    pub(crate) fn new(renew_every: Duration, refresh_every: Duration, now: Instant) -> Self {
        Self {
            renew_every,
            refresh_every,
            renewed: now,
            tried: now,
            refreshed: now,
        }
    }

    /// How often the thread ticks: as often as the shorter period, and at
    /// least every [`MAX_TICK`], so a renewal asked for waits no longer. A
    /// renewal period over [`MAX_TICK`] is split into equal ticks (rounded
    /// up to the nanosecond, so the last of them is not short of the
    /// period), so a renewal lands at its period rather than at the next
    /// tick past it, which can be most of a tick later. A refresh period
    /// shorter than that tick sets the tick as before. The tick is read
    /// when the thread starts: a period that the lease's stamp later
    /// lengthens is not split again. A tick that finds nothing due makes
    /// no request.
    pub(crate) fn tick_every(&self) -> Duration {
        split_tick(self.renew_every).min(self.refresh_every)
    }

    /// Whether the lease is due for renewal at `now`; true once for each
    /// period, whether or not the renewal then succeeds (a renewal that
    /// failed for a cause a retry can clear is tried again sooner, by
    /// [`Cadence::retry_due`]). A renewal `asked` for is due now, one more
    /// in its period: the period keeps its phase, so renewals stay in the
    /// tick of the refreshes they started with (renewals moved off the
    /// refreshes have the digest carry copies most of a period old, which
    /// readers then re-read).
    pub(super) fn renew_due(&mut self, now: Instant, asked: bool) -> bool {
        let periodic = now.duration_since(self.renewed) >= self.renew_every;
        if periodic {
            self.renewed = now;
        }
        let due = asked || periodic;
        if due {
            self.tried = now;
        }
        due
    }

    /// Whether a renewal that is `failing` (it did not land, for a cause a
    /// retry can clear) is tried again at `now`: once a quarter of the
    /// period, or a tick when that is longer, has passed since the last
    /// attempt. A retry keeps the period's phase, like a renewal asked for;
    /// a node whose renewals land makes none.
    pub(super) fn retry_due(&mut self, now: Instant, failing: bool) -> bool {
        let every = self
            .tick_every()
            .max(self.renew_every.checked_div(4).unwrap_or_default());
        let due = failing && now.duration_since(self.tried) >= every;
        if due {
            self.tried = now;
        }
        due
    }

    /// Renews every `every` from now on (a third of the lifetime stamped).
    pub(super) fn set_renew_every(&mut self, every: Duration) {
        self.renew_every = every;
    }

    /// Whether the fleet is due to be read again at `now`.
    pub(crate) fn refresh_due(&self, now: Instant) -> bool {
        now.duration_since(self.refreshed) >= self.refresh_every
    }

    /// The fleet was read at `now`; a read that failed is not noted, so the
    /// next tick tries again.
    pub(crate) fn refreshed(&mut self, now: Instant) {
        self.refreshed = now;
    }
}

/// `period` split into the fewest equal ticks of at most [`MAX_TICK`],
/// each rounded up to the nanosecond so that the ticks add up to at least
/// the period.
pub(crate) fn split_tick(period: Duration) -> Duration {
    let nanos = period.as_nanos();
    let parts = nanos.div_ceil(MAX_TICK.as_nanos()).max(1);
    u64::try_from(nanos.div_ceil(parts))
        .map_or(MAX_TICK, Duration::from_nanos)
        .min(MAX_TICK)
}

/// How a [`Renewal`] spaces its ticks.
#[derive(Clone, Copy)]
enum Pace {
    /// A wait of the interval after each tick ends.
    AfterTick,
    /// Ticks start an interval apart, however long one takes.
    StartToStart,
}

/// Runs a tick every interval until dropped.
pub struct Renewal {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Renewal {
    /// Starts the lease thread: `tick` every `every`, start to start. A
    /// slow tick (a renewal PUT the store was slow to take) does not push
    /// the next one later, so renewals keep their period and the margin a
    /// node holds its lease good for after one stays whole.
    /// `tick` is given the instant it was due at: due instants are at
    /// least `every` apart, so a period of `every` measured on them is due
    /// at every tick however late a tick wakes.
    pub fn spawn(
        every: Duration,
        tick: impl FnMut(Instant) + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::spawn_paced("lease-renewal", every, Pace::StartToStart, tick, || {})
    }

    /// Starts a thread called `name`: `tick`, then a wait of `every`.
    pub fn spawn_named(
        name: &str,
        every: Duration,
        tick: impl FnMut() + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::spawn_closing(name, every, tick, || {})
    }

    /// Starts a thread called `name`: `tick`, then a wait of `every`, and
    /// `last` once on that thread when the renewal is dropped, before the
    /// drop returns.
    pub fn spawn_closing(
        name: &str,
        every: Duration,
        mut tick: impl FnMut() + Send + 'static,
        last: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::spawn_paced(name, every, Pace::AfterTick, move |_| tick(), last)
    }

    fn spawn_paced(
        name: &str,
        every: Duration,
        pace: Pace,
        mut tick: impl FnMut(Instant) + Send + 'static,
        last: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let (flag, wake) = &*signal;
                let mut due = Instant::now().checked_add(every);
                loop {
                    let wait = match pace {
                        Pace::AfterTick => every,
                        Pace::StartToStart => {
                            due.map_or(every, |at| at.saturating_duration_since(Instant::now()))
                        }
                    };
                    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, wait, |stopped| !*stopped)
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        drop(stopped);
                        last();
                        return;
                    }
                    drop(stopped);
                    let now = Instant::now();
                    let at = match pace {
                        Pace::AfterTick => now,
                        // The instant it was due at, or now once it is a
                        // whole interval past: a late or overrun tick is
                        // followed at once by one tick, not one a slot.
                        Pace::StartToStart => due
                            .filter(|at| now.saturating_duration_since(*at) < every)
                            .map_or(now, |at| at.min(now)),
                    };
                    due = at.checked_add(every);
                    tick(at);
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Renewal {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            // A tick that panicked already ended the thread.
            let _ = thread.join();
        }
    }
}

/// Whether the lease is due for renewal at `now`: a third of the lifetime
/// the next renewal stamps after the last (the anchor's, when it is in
/// force), at once when a renewal was asked for, or sooner after one that
/// did not land (spec `docs/specs/renewal-retry`).
pub(crate) fn due(
    cadence: &mut Cadence,
    now: Instant,
    membership: &oss_cluster::lease::Membership,
) -> bool {
    // By what the lease in the store was stamped for, not what is wanted
    // next: a node going longer renews by the short stamp once more first.
    let third = u64::try_from(membership.stamped_lifetime_millis() / 3).unwrap_or(1);
    cadence.set_renew_every(Duration::from_millis(third.max(1)));
    cadence.renew_due(now, membership.take_renewal_request())
        || cadence.retry_due(now, membership.renewal_failing())
}

/// Says why a renewal failed. A node whose lease is written but not listed
/// (the members index is full) fails here every time, and nothing else
/// shows it.
pub(crate) fn report<E: std::fmt::Display>(renewed: Result<(), E>) {
    if let Err(e) = renewed {
        oss_obs::error!("lease renewal failed", why = &e.to_string());
    }
}

/// Tells the writer role how to ask whether this node's lease still stands:
/// the lease's own expiry against the clock, no request.
pub(super) fn stand_for_lease(
    role: &crate::writer::WriterRole,
    membership: &Arc<oss_cluster::lease::Membership>,
    clock: &Arc<dyn oss_cluster::lease::LeaseClock>,
) {
    let (membership, clock) = (Arc::clone(membership), Arc::clone(clock));
    role.set_lease_standing(Arc::new(move || {
        membership.self_valid_at(clock.now_millis())
    }));
}

/// Lets go of every shard the node holds once a renewal found its lease
/// revoked: a peer judged the process dead and may hold the shards by now,
/// so nothing is served from an engine the new owner has moved past. The
/// log is durable; the next request reopens a shard or is sent where it
/// lives. Costs no request.
pub(super) fn fence(
    membership: &oss_cluster::lease::Membership,
    role: &Arc<crate::writer::WriterRole>,
) {
    if membership.take_revoked() {
        // Its own thread: a slot lock held through a slow log append must
        // not hold up the renewal that keeps this node's lease alive.
        let role = Arc::clone(role);
        let spawned = std::thread::Builder::new()
            .name("lease-fence".into())
            .spawn(move || {
                let held = role.release_all();
                oss_obs::warn!("lease revoked or lapsed: shards released", shards = held);
            });
        if let Err(e) = spawned {
            oss_obs::error!("lease fence thread not started", why = &e.to_string());
        }
    }
}

#[cfg(test)]
#[path = "renew_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "renew_retry_tests.rs"]
mod retry_tests;

#[path = "renew_view.rs"]
mod view;
#[cfg(test)]
pub(super) use view::pace;
pub(super) use view::{ViewPlan, next_refresh_millis, refresh, view_source};

#[cfg(test)]
#[path = "renew_pace_tests.rs"]
mod pace_tests;
