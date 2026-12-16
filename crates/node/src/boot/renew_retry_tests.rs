//! Tests of the retry of a renewal that did not land (spec
//! `docs/specs/zone-loss-takeover` Z14).

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};

use super::{Cadence, due};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn a_failing_renewal_is_tried_again_at_each_tick_until_it_lands() {
    let start = Instant::now();
    // A 60 s lease: renewed every 20 s, the thread ticking every 5 s.
    let mut cadence = Cadence::new(ms(20_000), ms(20_000), start);
    assert!(cadence.renew_due(start + ms(20_000), false));
    assert!(!cadence.retry_due(start + ms(24_999), true));
    assert!(cadence.retry_due(start + ms(25_000), true), "the next tick");
    assert!(!cadence.retry_due(start + ms(26_000), true));
    assert!(cadence.retry_due(start + ms(30_000), true));
    // That one landed: no retry, and the period keeps the phase it had.
    assert!(!cadence.retry_due(start + ms(35_000), false));
    assert!(!cadence.renew_due(start + ms(39_999), false));
    assert!(cadence.renew_due(start + ms(40_000), false));
}

#[test]
fn a_retry_is_spaced_from_a_renewal_asked_for() {
    let start = Instant::now();
    let mut cadence = Cadence::new(ms(20_000), ms(20_000), start);
    assert!(cadence.renew_due(start + ms(10_000), true), "asked for");
    // That one failed: tried again a tick after it, not after the period's.
    assert!(!cadence.retry_due(start + ms(14_999), true));
    assert!(cadence.retry_due(start + ms(15_000), true));
}

#[test]
fn under_a_long_stamp_a_failing_renewal_is_tried_four_times_a_period() {
    let start = Instant::now();
    // The anchor's 300 s lease: renewed every 100 s.
    let mut cadence = Cadence::new(ms(100_000), ms(20_000), start);
    assert!(cadence.renew_due(start + ms(100_000), false));
    assert!(!cadence.retry_due(start + ms(105_000), true));
    assert!(!cadence.retry_due(start + ms(124_999), true));
    assert!(cadence.retry_due(start + ms(125_000), true), "a quarter on");
}

#[test]
fn a_renewal_the_store_failed_is_due_again_at_the_next_tick() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as Arc<dyn BlobStore>;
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
    let lease = oss_format::NodeLease::new("n", "e", "127.0.0.1:1", 0);
    membership.renew(&lease).expect("renew");
    let start = Instant::now();
    let mut cadence = Cadence::new(ms(20_000), ms(20_000), start);
    assert!(due(&mut cadence, start + ms(20_000), &membership));
    emulator.fail_next(S3Op::Put, 1);
    assert!(membership.renew(&lease).is_err());
    assert!(
        due(&mut cadence, start + ms(25_000), &membership),
        "tried again at the next tick, not the next period"
    );
    membership.renew(&lease).expect("renew");
    assert!(!due(&mut cadence, start + ms(30_000), &membership));
    assert!(!due(&mut cadence, start + ms(39_999), &membership));
    assert!(
        due(&mut cadence, start + ms(40_000), &membership),
        "the period keeps its phase"
    );
}
