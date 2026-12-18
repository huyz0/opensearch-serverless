//! Held watches over the real transport (`#[cfg(test)]`,
//! docs/specs/state-change-feed AC-7): a watch is answered soon after a
//! write under its prefix, is held for its hold with none, holds no
//! transport worker while it waits, and is answered when its leader stops
//! leading.

use std::thread;

use oss_blob::state::{WatchEvent, Watched};

use super::*;

type Page = (Vec<WatchEvent>, u64, bool);

// A whole answer of the group's feed through the register seam.
fn page(
    store: &oss_state::store::GroupStore<Group>,
    prefix: &str,
    after: Option<u64>,
    hold: Duration,
) -> Page {
    match store.watch(prefix, after, 100, hold).unwrap() {
        Some(Watched::Changes {
            events,
            token,
            more,
        }) => (events, token, more),
        other => panic!("{other:?}"),
    }
}

fn head(store: &oss_state::store::GroupStore<Group>, prefix: &str) -> u64 {
    let (events, token, more) = page(store, prefix, None, Duration::ZERO);
    assert!(events.is_empty() && !more);
    token
}

fn held(c: &Cluster) -> u64 {
    (0..3)
        .filter_map(|i| c.members[i].slot.get())
        .map(|s| s.watchers())
        .sum()
}

// Watches `prefix` from `after` on a thread of its own.
fn spawn_watch(
    c: &Cluster,
    prefix: &'static str,
    after: u64,
    hold: Duration,
) -> thread::JoinHandle<(Page, Duration)> {
    let store = c.client();
    thread::spawn(move || {
        let started = Instant::now();
        let got = page(&store, prefix, Some(after), hold);
        (got, started.elapsed())
    })
}

#[test]
fn a_held_watch_is_answered_by_a_write_under_its_prefix_and_by_no_other() {
    let cluster = Cluster::new("watch-wake", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    let from = head(&store, "w/");
    let waiting = spawn_watch(&cluster, "w/", from, Duration::from_secs(15));
    cluster.wait("the watch to be held", |c| held(c) == 1);
    store.create("x/1", b"v").unwrap();
    thread::sleep(Duration::from_millis(400));
    assert_eq!(held(&cluster), 1, "a write elsewhere wakes nobody");
    let wrote = Instant::now();
    store.create("w/1", b"v").unwrap();
    let ((events, token, more), _) = waiting.join().unwrap();
    assert!(
        wrote.elapsed() < Duration::from_secs(2),
        "{:?}",
        wrote.elapsed()
    );
    assert!(!more);
    let keys: Vec<&str> = events.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["w/1"]);
    assert!(token >= from);
    assert!(events[0].generation.is_some());
    assert_eq!(held(&cluster), 0);
}

#[test]
fn a_watch_with_nothing_to_tell_is_held_for_its_hold_then_answered_empty() {
    let cluster = Cluster::new("watch-hold", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    let from = head(&store, "w/");
    let ((events, token, more), took) =
        spawn_watch(&cluster, "w/", from, Duration::from_millis(800))
            .join()
            .unwrap();
    assert!(events.is_empty() && !more);
    assert!(token >= from);
    assert!(took >= Duration::from_millis(700), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
}

#[test]
fn held_watches_take_no_transport_worker() {
    let cluster = Cluster::new("watch-workers", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    let from = head(&store, "w/");
    // More watches than the call lane has workers (8).
    let waiting: Vec<_> = (0..12)
        .map(|_| spawn_watch(&cluster, "w/", from, Duration::from_secs(15)))
        .collect();
    cluster.wait("every watch held", |c| held(c) == 12);
    // The node's group health reports them.
    let reported: u64 = (0..3)
        .filter_map(|i| cluster.members[i].starter.as_ref())
        .map(|s| s.health().read().watchers)
        .sum();
    assert_eq!(reported, 12);
    let started = Instant::now();
    store.create("other/1", b"v").unwrap();
    let mut buf = [0_u8; 8];
    assert!(store.read("other/1", &mut buf).unwrap().is_some());
    assert!(started.elapsed() < Duration::from_secs(2));
    store.create("w/2", b"v").unwrap();
    for w in waiting {
        let ((events, _, _), _) = w.join().unwrap();
        assert_eq!(events.len(), 1);
    }
}

#[test]
fn a_leader_that_stops_leading_answers_its_held_watches_at_their_token() {
    let mut cluster = Cluster::new("watch-stepdown", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    let from = head(&store, "w/");
    let leader = cluster.leader().unwrap();
    let waiting = spawn_watch(&cluster, "w/", from, Duration::from_secs(18));
    cluster.wait("the watch to be held", |c| held(c) == 1);
    // Without its followers the leader steps down (it checks its quorum).
    for i in (0..3).filter(|i| *i != leader) {
        cluster.stop(i);
    }
    let ((events, token, more), took) = waiting.join().unwrap();
    assert!(events.is_empty() && !more);
    assert!(token >= from);
    assert!(took < Duration::from_secs(12), "{took:?}");
}
