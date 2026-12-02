//! A peer too busy to answer: its refusals are retried after a backoff,
//! and a peer that keeps refusing is given up on.

use super::*;

// docs/specs/reader-warm-copy AC-6
#[test]
fn a_busy_peers_refusals_are_retried_after_a_backoff_and_the_copy_still_completes() {
    let a = oss_testkit::TempDir::new("warm-copy-busy");
    let b = oss_testkit::TempDir::new("warm-copy-busy-joiner");
    let peer = rig(a.path());
    let joiner = cache(b.path());
    let fake = Fake::new(&peer);
    // The first batch is refused twice, as a peer serving its limit does.
    fake.refuse_first.set(2);
    let progress = Progress::default();
    let sleeps = Sleeps::default();
    let outcome = copy_from_peer(
        &fake,
        &Ours(Arc::clone(&peer.expected)),
        &joiner,
        &settings(1 << 40),
        &sleeps,
        &progress,
        &never,
    );
    assert_eq!(outcome, Outcome::Done);
    assert!(progress.copied() > 0);
    assert_eq!(
        progress.named(),
        progress.copied(),
        "everything named was taken"
    );
    let waits = sleeps.0.borrow();
    assert_eq!(
        &waits[..2],
        [Duration::from_millis(25), Duration::from_millis(50)],
        "each retry waits twice as long as the one before"
    );
}

// docs/specs/reader-warm-copy AC-12
#[test]
fn a_hot_set_the_busy_peer_refused_is_asked_again() {
    let a = oss_testkit::TempDir::new("warm-copy-hot-busy");
    let b = oss_testkit::TempDir::new("warm-copy-hot-busy-joiner");
    let peer = rig(a.path());
    let joiner = cache(b.path());
    let fake = Fake::new(&peer);
    fake.hot_refuse_first.set(3);
    let progress = Progress::default();
    let sleeps = Sleeps::default();
    let outcome = copy_from_peer(
        &fake,
        &Ours(Arc::clone(&peer.expected)),
        &joiner,
        &settings(1 << 40),
        &sleeps,
        &progress,
        &never,
    );
    assert_eq!(outcome, Outcome::Done);
    assert!(progress.copied() > 0);
    assert_eq!(
        &sleeps.0.borrow()[..3],
        [
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(100)
        ],
        "a backoff after each refusal"
    );
}

// docs/specs/reader-warm-copy AC-6
#[test]
fn a_peer_that_keeps_refusing_is_given_up_on_after_a_bounded_number_of_tries() {
    let a = oss_testkit::TempDir::new("warm-copy-refuses");
    let b = oss_testkit::TempDir::new("warm-copy-refuses-joiner");
    let peer = rig(a.path());
    let joiner = cache(b.path());
    let fake = Fake::new(&peer);
    fake.refuse_all.set(true);
    let progress = Progress::default();
    let sleeps = Sleeps::default();
    let outcome = copy_from_peer(
        &fake,
        &Ours(Arc::clone(&peer.expected)),
        &joiner,
        &settings(1 << 40),
        &sleeps,
        &progress,
        &never,
    );
    assert_eq!(outcome, Outcome::Unreachable);
    assert_eq!(
        fake.calls.get(),
        PAGES_ATTEMPTS,
        "the first batch only, tried a bounded number of times"
    );
    assert_eq!(
        sleeps.0.borrow().len(),
        PAGES_ATTEMPTS - 1,
        "a backoff between tries"
    );
    assert_eq!(
        progress.named(),
        0,
        "what the peer would not give is not waited for"
    );
}
