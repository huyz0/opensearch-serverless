//! Reads of a prefix over the real transport (`#[cfg(test)]`): held
//! watches (docs/specs/state-change-feed AC-7), answered soon after a
//! write under their prefix, held for their hold with none, holding no
//! transport worker while they wait, and answered when their leader stops
//! leading; and listings with values (docs/specs/metadata-on-state AC-34).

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
    // The count is published once a turn of the group's loop, which may
    // come just after the answer reached the client: it falls within a
    // turn, well before the 15 s hold would let a leaked watch go.
    let until = Instant::now().checked_add(Duration::from_secs(2)).unwrap();
    while held(&cluster) != 0 {
        assert!(Instant::now() < until, "a watch is still held");
        thread::sleep(Duration::from_millis(20));
    }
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

#[test]
fn a_listing_with_values_pages_the_registers_through_the_seam() {
    let cluster = Cluster::new("values", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    let mut written = Vec::new();
    for i in 0..5 {
        let key = format!("l/{i}");
        let oss_blob::register::SwapOutcome::Applied(g) =
            store.create(&key, format!("value {i}").as_bytes()).unwrap()
        else {
            panic!()
        };
        written.push((key, g, format!("value {i}").into_bytes()));
    }
    store.create("m/0", b"elsewhere").unwrap();
    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        // LIST: a loopback group; no store request. 20 bytes: two registers
        // of 3 key and 7 value bytes a page.
        let page = store
            .list_values("l/", after.as_deref(), 20, &mut |k, g, v| {
                seen.push((k.to_owned(), g, v.to_vec()));
            })
            .unwrap()
            .expect("the group serves a listing with values");
        pages += 1;
        after = seen.last().map(|(k, _, _)| k.clone());
        if !page.truncated {
            break;
        }
    }
    assert_eq!(seen, written);
    assert_eq!(pages, 3);
}
