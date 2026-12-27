//! Tests of the lease thread's cadence and refresh (`#[cfg(test)]` only).

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn it_ticks_until_dropped_and_then_stops() {
    let ticks = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&ticks);
    let renewal = Renewal::spawn(Duration::from_millis(5), move |_| {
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
fn a_slow_tick_does_not_push_the_next_one_later() {
    // Ticks of 150 ms every 200 ms: started 200 ms apart, not 350 (a lease
    // renewal period stretched by its own slow store write eats the
    // margin the node holds its lease good for after it).
    let starts = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&starts);
    let renewal = Renewal::spawn(Duration::from_millis(200), move |_| {
        seen.lock().unwrap().push(Instant::now());
        std::thread::sleep(Duration::from_millis(150));
    })
    .expect("spawns");
    let begin = Instant::now();
    while starts.lock().unwrap().len() < 6 {
        assert!(begin.elapsed() < Duration::from_secs(20), "no ticks");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(renewal);
    let starts = starts.lock().unwrap().clone();
    let five = starts[5].duration_since(starts[0]);
    // Waiting a period after each tick takes at least 5 x 350 ms.
    assert!(
        five < Duration::from_millis(1_600),
        "five periods took {five:?}"
    );
}

#[test]
fn every_tick_is_due_by_a_period_of_the_interval_however_long_ticks_take() {
    // Ticks that take 0 to 80 ms every 50 ms: some overrun, some wake late.
    // A renewal period of the interval, measured on the instants each tick
    // is given, is due at every tick: none is skipped to the next.
    let start = Instant::now();
    let cadence = Arc::new(Mutex::new(Cadence::new(ms(50), ms(50), start)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (checking, noting) = (Arc::clone(&cadence), Arc::clone(&seen));
    let mut n = 0u64;
    let renewal = Renewal::spawn(ms(50), move |at| {
        let due = checking.lock().unwrap().renew_due(at, false);
        noting.lock().unwrap().push((at, due));
        n += 1;
        std::thread::sleep(ms((n * 37) % 81));
    })
    .expect("spawns");
    while seen.lock().unwrap().len() < 20 {
        assert!(start.elapsed() < Duration::from_secs(20), "no ticks");
        std::thread::sleep(ms(10));
    }
    drop(renewal);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|(_, due)| *due), "a tick not due: {seen:?}");
    assert!(
        seen.windows(2)
            .all(|w| w[1].0.duration_since(w[0].0) >= ms(50)),
        "due instants closer than the interval: {seen:?}"
    );
}

#[test]
fn a_tick_late_by_more_than_an_interval_is_caught_up_once() {
    // The first tick takes 2.5 intervals: one tick follows at once, then
    // the period counts from it. Catching up each slot missed would renew
    // twice back to back.
    let starts = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&starts);
    let renewal = Renewal::spawn(ms(50), move |_| {
        let mut starts = seen.lock().unwrap();
        starts.push(Instant::now());
        let first = starts.len() == 1;
        drop(starts);
        if first {
            std::thread::sleep(ms(125));
        }
    })
    .expect("spawns");
    let begin = Instant::now();
    while starts.lock().unwrap().len() < 4 {
        assert!(begin.elapsed() < Duration::from_secs(20), "no ticks");
        std::thread::sleep(ms(10));
    }
    drop(renewal);
    let starts = starts.lock().unwrap().clone();
    let slow_ended = starts[0] + ms(125);
    let at_once = starts[1..]
        .iter()
        .filter(|s| s.duration_since(slow_ended) < ms(25))
        .count();
    assert!(at_once <= 1, "{at_once} ticks right after the slow one");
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
fn a_renewal_period_over_the_longest_tick_renews_on_time() {
    // A 15.1 s lifetime renews every 5,033 ms. Ticks of 5 s would renew
    // every second tick, 10 s apart, past the 9.6 s the node holds its
    // lease good for; ticks that divide the period renew at each period.
    let renew = 5_033;
    let start = Instant::now();
    let mut cadence = Cadence::new(ms(renew), ms(renew), start);
    let every = cadence.tick_every();
    assert!(every <= Duration::from_secs(5), "{every:?}");
    let mut renewed = Vec::new();
    let mut n = 1u32;
    while every.saturating_mul(n) <= ms(renew * 10) {
        let now = start + every.saturating_mul(n);
        if cadence.renew_due(now, false) {
            renewed.push(now);
        }
        n += 1;
    }
    assert_eq!(renewed.len(), 10, "{renewed:?}");
    assert!(
        renewed
            .windows(2)
            .all(|w| w[1].duration_since(w[0]) < ms(renew + 10)),
        "{renewed:?}"
    );
}

#[test]
fn a_period_split_into_ticks_renews_on_its_last_tick() {
    // 10,001 ms in three ticks: truncated to the nanosecond, three ticks
    // fall short of the period and the renewal waits a fourth.
    for renew in [10_001, 30_001, 20_000] {
        let start = Instant::now();
        let mut cadence = Cadence::new(ms(renew), ms(renew), start);
        let every = cadence.tick_every();
        let parts = u32::try_from(renew.div_ceil(5_000)).expect("small");
        let due: Vec<u32> = (1..=parts * 3)
            .filter(|&n| cadence.renew_due(start + every.saturating_mul(n), false))
            .collect();
        assert_eq!(due, vec![parts, parts * 2, parts * 3], "{renew} ms");
    }
}

#[test]
fn every_split_covers_its_period_in_ticks_of_at_most_five_seconds() {
    for renew in (1..=600_000u64).step_by(7) {
        let tick = split_tick(ms(renew));
        let parts = u32::try_from(renew.div_ceil(5_000)).expect("small");
        assert!(tick <= MAX_TICK, "{renew} ms: {tick:?}");
        assert!(
            tick.saturating_mul(parts) >= ms(renew),
            "{renew} ms: {tick:?}"
        );
        assert!(
            tick.saturating_mul(parts) < ms(renew) + Duration::from_micros(1),
            "{renew} ms: {tick:?}"
        );
    }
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
fn an_asked_renewal_is_due_now_and_keeps_the_period() {
    let start = Instant::now();
    let mut cadence = Cadence::new(ms(1000), ms(1000), start);
    assert!(!cadence.renew_due(start + ms(10), false));
    assert!(cadence.renew_due(start + ms(10), true), "asked for");
    assert!(
        !cadence.refresh_due(start + ms(10)),
        "the refresh keeps its own period"
    );
    assert!(!cadence.renew_due(start + ms(999), false));
    assert!(
        cadence.renew_due(start + ms(1000), false),
        "the period keeps its phase: renewals stay in the refreshes' tick"
    );
    assert!(cadence.refresh_due(start + ms(1000)));
    assert!(!cadence.renew_due(start + ms(1999), false));
    assert!(cadence.renew_due(start + ms(2000), false));
}

#[test]
fn a_renewal_due_by_its_period_leaves_the_refresh_to_its_own() {
    let start = Instant::now();
    let mut cadence = Cadence::new(ms(1000), ms(2000), start);
    assert!(cadence.renew_due(start + ms(1000), false));
    assert!(!cadence.refresh_due(start + ms(1000)));
    assert!(cadence.refresh_due(start + ms(2000)));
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
fn an_hour_of_ticks_renews_180_times_at_the_lease_time_and_36_under_the_anchor_80_percent_fewer() {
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
