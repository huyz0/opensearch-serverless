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
pub(super) struct Cadence {
    renew_every: Duration,
    refresh_every: Duration,
    renewed: Instant,
    refreshed: Instant,
    /// Set by a renewal asked for, so the fleet is read in the same tick.
    refresh_asked: bool,
}

impl Cadence {
    /// A cadence starting at `now`.
    pub(super) fn new(renew_every: Duration, refresh_every: Duration, now: Instant) -> Self {
        Self {
            renew_every,
            refresh_every,
            renewed: now,
            refreshed: now,
            refresh_asked: false,
        }
    }

    /// How often the thread ticks: as often as the shorter period, and at
    /// least every [`MAX_TICK`], so a renewal asked for waits no longer. A
    /// tick that finds nothing due makes no request.
    pub(super) fn tick_every(&self) -> Duration {
        self.renew_every.min(self.refresh_every).min(MAX_TICK)
    }

    /// Whether the lease is due for renewal at `now`; true once for each
    /// period, whether or not the renewal then succeeds (a renewal that
    /// failed for a cause a retry can clear is tried again sooner, by
    /// [`Cadence::retry_due`]). A renewal `asked` for is due now and starts
    /// the period afresh, and the refresh period with it: the fleet is read
    /// in the same tick, so renewals and refreshes keep the phase they start
    /// with (renewals moved alone, as a node's first renewal with the
    /// heartbeat on moves them, had its fleet re-read far more leases).
    pub(super) fn renew_due(&mut self, now: Instant, asked: bool) -> bool {
        let due = asked || now.duration_since(self.renewed) >= self.renew_every;
        if due {
            self.renewed = now;
            self.refresh_asked |= asked;
        }
        due
    }

    /// Whether a renewal that is `failing` (it did not land, for a cause a
    /// retry can clear) is tried again at `now`: once a quarter of the
    /// period, or a tick when that is longer, has passed since the last
    /// attempt. Each retry starts the period afresh, so the first that lands
    /// is the period's renewal; a node whose renewals land makes none.
    pub(super) fn retry_due(&mut self, now: Instant, failing: bool) -> bool {
        let every = (self.tick_every()).max(self.renew_every.checked_div(4).unwrap_or_default());
        let due = failing && now.duration_since(self.renewed) >= every;
        if due {
            self.renewed = now;
        }
        due
    }

    /// Renews every `every` from now on (a third of the lifetime stamped).
    pub(super) fn set_renew_every(&mut self, every: Duration) {
        self.renew_every = every;
    }

    /// Whether the fleet is due to be read again at `now`.
    pub(super) fn refresh_due(&self, now: Instant) -> bool {
        self.refresh_asked || now.duration_since(self.refreshed) >= self.refresh_every
    }

    /// The fleet was read at `now`; a read that failed is not noted, so the
    /// next tick tries again.
    pub(super) fn refreshed(&mut self, now: Instant) {
        self.refreshed = now;
        self.refresh_asked = false;
    }
}

/// Runs a tick every interval until dropped.
pub struct Renewal {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Renewal {
    /// Starts the thread: `tick` every `every`.
    pub fn spawn(every: Duration, tick: impl FnMut() + Send + 'static) -> std::io::Result<Self> {
        Self::spawn_named("lease-renewal", every, tick)
    }

    /// Starts a thread called `name`: `tick` every `every`.
    pub fn spawn_named(
        name: &str,
        every: Duration,
        tick: impl FnMut() + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::spawn_closing(name, every, tick, || {})
    }

    /// Starts a thread called `name`: `tick` every `every`, and `last` once
    /// on that thread when the renewal is dropped, before the drop returns.
    pub fn spawn_closing(
        name: &str,
        every: Duration,
        mut tick: impl FnMut() + Send + 'static,
        last: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let (flag, wake) = &*signal;
                loop {
                    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, every, |stopped| !*stopped)
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        drop(stopped);
                        last();
                        return;
                    }
                    drop(stopped);
                    tick();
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
/// did not land (spec `docs/specs/zone-loss-takeover` Z14).
pub(super) fn due(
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

/// With `serverless.lease.peer_view` on, where a refresh asks a peer for its
/// view first, and the oldest view it takes (the refresh period); and the
/// cluster settings, for the digest's pace.
pub(super) fn view_source(
    config: &super::NodeConfig,
    (client, auth): (
        &Arc<oss_transport::client::Client>,
        &Arc<oss_transport::auth::Authenticator>,
    ),
    membership: &Arc<oss_cluster::lease::Membership>,
    settings: Arc<oss_types::settings::Live>,
) -> ViewPlan {
    let source = config.lease_peer_view.then(|| {
        crate::lease_view::TransportViewSource::new(
            Arc::clone(client),
            Arc::clone(auth),
            Arc::clone(membership),
            &config.node_id,
            config.renew_every().checked_div(8).unwrap_or_default(),
        )
    });
    let max_age = i64::try_from(config.refresh_every().as_millis()).unwrap_or(i64::MAX);
    (source, max_age, settings)
}

/// Where a refresh takes a peer's view from, the oldest it takes, and the
/// cluster settings in force.
pub(super) type ViewPlan = (
    Option<crate::lease_view::TransportViewSource>,
    i64,
    Arc<oss_types::settings::Live>,
);

/// One refresh of the fleet's leases: from a peer's view when a source is set
/// and one is young enough, else from the store; `None` when it failed. Also
/// made between refresh periods when this node writes the digest and its
/// next write is due (`serverless.lease.digest.fast_min_members`).
pub(super) fn refresh(
    membership: &oss_cluster::lease::Membership,
    (source, max_age_millis, settings): &ViewPlan,
    due: bool,
) -> Option<oss_cluster::lease::Refreshed> {
    pace(membership, &*settings.current());
    // A renewal that landed after failing ones moved the renewal period:
    // the refresh follows it, as it follows a renewal asked for.
    let due = membership.take_refresh_request() || due;
    if !due && !membership.digest_due() {
        return None;
    }
    match source {
        Some(source) => membership
            .refresh_from_peer(source, *max_age_millis)
            .ok()
            .map(|(refreshed, _)| refreshed),
        None => membership.refresh().ok(),
    }
}

/// Puts the digest pace the cluster settings name in force; a value the
/// setting refuses keeps the pace in force.
pub(super) fn pace(
    membership: &oss_cluster::lease::Membership,
    source: &dyn oss_types::settings::Source,
) {
    match oss_cluster::lease::DIGEST_FAST_MIN_MEMBERS.get(source) {
        Ok(min) => membership.set_digest_fast_min_members(usize::try_from(min).unwrap_or(0)),
        Err(why) => eprintln!(
            "cluster settings: {}; the lease digest pace in force is kept",
            why.message
        ),
    }
}

/// Says why a renewal failed. A node whose lease is written but not listed
/// (the members index is full) fails here every time, and nothing else
/// shows it.
pub(super) fn report<E: std::fmt::Display>(renewed: Result<(), E>) {
    if let Err(e) = renewed {
        eprintln!("lease renewal failed: {e}");
    }
}

#[cfg(test)]
#[path = "renew_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "renew_retry_tests.rs"]
mod retry_tests;

#[cfg(test)]
#[path = "renew_pace_tests.rs"]
mod pace_tests;
