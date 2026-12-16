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
}

impl Cadence {
    /// A cadence starting at `now`.
    pub(super) fn new(renew_every: Duration, refresh_every: Duration, now: Instant) -> Self {
        Self {
            renew_every,
            refresh_every,
            renewed: now,
            refreshed: now,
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
    /// the period afresh.
    pub(super) fn renew_due(&mut self, now: Instant, asked: bool) -> bool {
        let due = asked || now.duration_since(self.renewed) >= self.renew_every;
        if due {
            self.renewed = now;
        }
        due
    }

    /// Whether a renewal that is `failing` (it did not land, for a cause a
    /// retry can clear) is tried again at `now`: once a quarter of the
    /// period, or a tick when that is longer, has passed since the last
    /// attempt. Each retry starts the period afresh, so the first that lands
    /// is the period's renewal; a node whose renewals land makes none.
    pub(super) fn retry_due(&mut self, now: Instant, failing: bool) -> bool {
        let every = self
            .tick_every()
            .max(self.renew_every.checked_div(4).unwrap_or_default());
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
        now.duration_since(self.refreshed) >= self.refresh_every
    }

    /// The fleet was read at `now`; a read that failed is not noted, so the
    /// next tick tries again.
    pub(super) fn refreshed(&mut self, now: Instant) {
        self.refreshed = now;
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
/// did not land (spec `docs/specs/renewal-retry`).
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
/// view first, and the oldest view it takes (the refresh period).
pub(super) fn view_source(
    config: &super::NodeConfig,
    client: &Arc<oss_transport::client::Client>,
    auth: &Arc<oss_transport::auth::Authenticator>,
    membership: &Arc<oss_cluster::lease::Membership>,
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
    (source, max_age)
}

/// Where a refresh takes a peer's view from, and the oldest it takes.
pub(super) type ViewPlan = (Option<crate::lease_view::TransportViewSource>, i64);

/// One refresh of the fleet's leases: from a peer's view when a source is set
/// and one is young enough, else from the store; `None` when it failed.
pub(super) fn refresh(
    membership: &oss_cluster::lease::Membership,
    (source, max_age_millis): &ViewPlan,
    due: bool,
) -> Option<oss_cluster::lease::Refreshed> {
    // A peer's dead notice asks for a refresh before the period is up.
    if !(due || membership.take_refresh_request()) {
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

/// Says why a renewal failed. A node whose lease is written but not listed
/// (the members index is full) fails here every time, and nothing else
/// shows it.
pub(super) fn report<E: std::fmt::Display>(renewed: Result<(), E>) {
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
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn it_ticks_until_dropped_and_then_stops() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&ticks);
        let renewal = Renewal::spawn(Duration::from_millis(5), move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })
        .expect("spawns");
        let start = Instant::now();
        while ticks.load(Ordering::SeqCst) < 3 {
            assert!(start.elapsed() < Duration::from_secs(10), "no ticks");
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(renewal);
        let after = ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(ticks.load(Ordering::SeqCst), after);
    }

    #[test]
    fn the_last_call_runs_once_after_the_final_tick_before_the_drop_returns() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let (ticks, last) = (Arc::clone(&order), Arc::clone(&order));
        let renewal = Renewal::spawn_closing(
            "t",
            Duration::from_millis(5),
            move || ticks.lock().unwrap().push("tick"),
            move || last.lock().unwrap().push("last"),
        )
        .expect("spawns");
        while order.lock().unwrap().len() < 2 {
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(renewal);
        let seen = order.lock().unwrap().clone();
        assert_eq!(seen.iter().filter(|s| **s == "last").count(), 1);
        assert_eq!(seen.last(), Some(&"last"));
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The first tick's reads and renewals over `ticks` ticks, as the thread
    /// would make them (every read succeeding).
    fn run(renew: u64, refresh: u64, ticks: u64) -> (u64, u64) {
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(renew), ms(refresh), start);
        let every = cadence.tick_every();
        let (mut renewals, mut reads) = (0, 0);
        for n in 1..=ticks {
            let now = start
                .checked_add(every.saturating_mul(u32::try_from(n).expect("small")))
                .expect("in range");
            if cadence.renew_due(now, false) {
                renewals = u64::saturating_add(renewals, 1);
            }
            if cadence.refresh_due(now) {
                reads = u64::saturating_add(reads, 1);
                cadence.refreshed(now);
            }
        }
        (renewals, reads)
    }

    #[test]
    fn with_equal_periods_each_tick_renews_and_reads() {
        assert_eq!(run(1000, 1000, 10), (10, 10));
    }

    #[test]
    fn a_faster_read_ticks_at_its_period_and_renews_on_its_own() {
        // Reading every 200 ms for 10 s: 50 reads, and the 1 s renewal 10.
        assert_eq!(
            Cadence::new(ms(1000), ms(200), Instant::now()).tick_every(),
            ms(200)
        );
        assert_eq!(run(1000, 200, 50), (10, 50));
    }

    #[test]
    fn a_slower_read_ticks_at_the_renewal_and_reads_on_its_own() {
        // Renewing every 1 s for 10 s: 10 renewals, and the 2.5 s read 3 (at
        // ticks 3, 6 and 9: a read lands at the first tick past its period).
        assert_eq!(
            Cadence::new(ms(1000), ms(2500), Instant::now()).tick_every(),
            ms(1000)
        );
        assert_eq!(run(1000, 2500, 10), (10, 3));
    }

    #[test]
    fn a_read_that_failed_is_due_again_at_the_next_tick() {
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(1000), ms(1000), start);
        let tick = start + ms(1000);
        assert!(cadence.refresh_due(tick));
        // Not noted: still due a tick later.
        assert!(cadence.refresh_due(tick + ms(1000)));
        cadence.refreshed(tick);
        assert!(!cadence.refresh_due(tick + ms(500)));
    }

    #[test]
    fn a_long_period_still_ticks_every_five_seconds_so_an_asked_renewal_is_prompt() {
        let long = Cadence::new(
            Duration::from_secs(100),
            Duration::from_secs(100),
            Instant::now(),
        );
        assert_eq!(long.tick_every(), Duration::from_secs(5));
    }

    #[test]
    fn an_asked_renewal_is_due_now_and_restarts_the_period() {
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(1000), ms(1000), start);
        assert!(!cadence.renew_due(start + ms(10), false));
        assert!(cadence.renew_due(start + ms(10), true), "asked for");
        assert!(
            !cadence.renew_due(start + ms(1009), false),
            "the period counts from the asked renewal"
        );
        assert!(cadence.renew_due(start + ms(1010), false));
    }

    #[test]
    fn the_renewal_period_is_a_third_of_the_lifetime_stamped_and_follows_a_change() {
        use oss_blob::{BlobStore, Emulator};
        use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let membership = Membership::new(
            store,
            "d/",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 60_000,
                max_members: 8,
                conditional_deletes: false,
            },
        )
        .expect("membership");
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(20_000), ms(20_000), start);
        assert!(!due(&mut cadence, start + ms(19_999), &membership));
        assert!(due(&mut cadence, start + ms(20_000), &membership));
        let renewed = || {
            membership
                .renew(&oss_format::NodeLease::new("n", "e", "127.0.0.1:1", 0))
                .expect("renew");
        };
        renewed();
        membership.set_stamp_lifetime(Some(300_000));
        // The lease in the store is still a short one: due by its stamp.
        assert!(!due(&mut cadence, start + ms(39_999), &membership));
        assert!(due(&mut cadence, start + ms(40_000), &membership));
        renewed();
        assert!(
            !due(&mut cadence, start + ms(139_999), &membership),
            "100 s once a long one is written"
        );
        assert!(due(&mut cadence, start + ms(140_000), &membership));
        membership.set_stamp_lifetime(None);
        assert!(
            due(&mut cadence, start + ms(140_001), &membership),
            "cut back at once"
        );
    }

    #[test]
    fn an_hour_of_ticks_renews_180_times_at_the_lease_time_and_36_under_the_anchor_80_percent_fewer()
     {
        use oss_blob::{BlobStore, Emulator};
        use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
        let hour = |stamp: Option<i64>| {
            let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
            let membership = Membership::new(
                store,
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 8,
                    conditional_deletes: false,
                },
            )
            .expect("membership");
            membership.set_stamp_lifetime(stamp);
            let start = Instant::now();
            let mut cadence = Cadence::new(ms(20_000), ms(20_000), start);
            let every = cadence.tick_every();
            (1..=720_u32)
                .filter(|n| {
                    let renewing = due(&mut cadence, start + every * *n, &membership);
                    if renewing {
                        membership
                            .renew(&oss_format::NodeLease::new("n", "e", "127.0.0.1:1", 0))
                            .expect("renew");
                    }
                    renewing
                })
                .count()
        };
        assert_eq!(hour(None), 180);
        assert_eq!(hour(Some(300_000)), 36);
    }

    /// A renewal that failed for good (a duplicate id, a lease that does not
    /// fit) is not failing, and waits its period.
    #[test]
    fn a_renewal_not_failing_is_due_once_a_period_even_when_it_failed() {
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(1000), ms(1000), start);
        assert!(!cadence.renew_due(start + ms(999), false));
        assert!(cadence.renew_due(start + ms(1000), false));
        assert!(
            !cadence.renew_due(start + ms(1500), false),
            "not again before the period"
        );
        assert!(!cadence.retry_due(start + ms(1500), false));
        assert!(cadence.renew_due(start + ms(2000), false));
    }
}

#[cfg(test)]
#[path = "renew_retry_tests.rs"]
mod retry_tests;
