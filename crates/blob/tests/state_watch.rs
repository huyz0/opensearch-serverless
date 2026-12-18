//! The state store's optional change feed (docs/specs/state-change-feed,
//! AC-2): an object store has none and makes no request for a watch; the
//! in-memory store answers from the head, lists changes after a token
//! under a prefix, cuts pages, refuses a token it no longer covers, and
//! holds a call until a change lands or the hold passes.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use oss_blob::state::{MEM_FEED_EVENTS, MeteredState, StateCounts, StateOp, Watched};
use oss_blob::{BlobState, BlobStore, Emulator, MemState, StateStore};

const NOW: Duration = Duration::ZERO;

fn token(w: Option<Watched>) -> u64 {
    match w {
        Some(Watched::Changes { token, .. }) => token,
        other => panic!("changes, got {other:?}"),
    }
}

fn keys(w: &Option<Watched>) -> Vec<String> {
    match w {
        Some(Watched::Changes { events, .. }) => events.iter().map(|e| e.key.clone()).collect(),
        other => panic!("changes, got {other:?}"),
    }
}

#[test]
fn an_object_store_keeps_no_feed_and_a_watch_makes_no_request() {
    let store = Arc::new(Emulator::new(1 << 20, 1));
    let state = BlobState::new(store.clone());
    let before = store.meter().total();
    assert_eq!(
        state
            .watch("p/", Some(0), 10, Duration::from_secs(5))
            .unwrap(),
        None
    );
    assert_eq!(state.watch("p/", None, 10, NOW).unwrap(), None);
    assert_eq!(store.meter().total(), before);
}

#[test]
fn the_memory_store_lists_creates_swaps_and_deletes_after_a_token() {
    let state = MemState::new(1 << 20);
    let head = token(state.watch("p/", None, 10, NOW).unwrap());
    let g = match state.create("p/a", b"1").unwrap() {
        oss_blob::SwapOutcome::Applied(g) => g,
        other => panic!("{other:?}"),
    };
    state.create("q/x", b"1").unwrap();
    let g2 = match state.swap("p/a", g, b"2").unwrap() {
        oss_blob::SwapOutcome::Applied(g) => g,
        other => panic!("{other:?}"),
    };
    assert!(state.delete("p/a", g2).unwrap());
    let all = state.watch("p/", Some(head), 10, NOW).unwrap();
    let Some(Watched::Changes {
        events,
        token,
        more,
    }) = all
    else {
        panic!("changes")
    };
    assert_eq!(
        events.iter().map(|e| e.generation).collect::<Vec<_>>(),
        [Some(g), Some(g2), None]
    );
    assert!(events.iter().all(|e| e.key == "p/a"), "the prefix filters");
    assert!(!more);
    assert_eq!(token, head + 4, "the token covers the other prefix too");
    // Nothing since: an empty page at once with no hold.
    assert_eq!(
        keys(&state.watch("p/", Some(token), 10, NOW).unwrap()),
        Vec::<String>::new()
    );
}

#[test]
fn a_cut_page_says_more_follow_and_resumes_where_it_stopped() {
    let state = MemState::new(1 << 20);
    for k in ["p/1", "p/2", "p/3"] {
        state.create(k, b"").unwrap();
    }
    let first = state.watch("p/", Some(0), 2, NOW).unwrap();
    assert_eq!(keys(&first), ["p/1", "p/2"]);
    let Some(Watched::Changes { token, more, .. }) = first else {
        panic!("changes")
    };
    assert!(more);
    let rest = state.watch("p/", Some(token), 2, NOW).unwrap();
    assert_eq!(keys(&rest), ["p/3"]);
    assert!(matches!(rest, Some(Watched::Changes { more: false, .. })));
}

#[test]
fn a_token_the_feed_no_longer_covers_is_too_old() {
    let state = MemState::new(64 << 20);
    for i in 0..=MEM_FEED_EVENTS {
        state.create(&format!("k/{i}"), b"").unwrap();
    }
    assert_eq!(
        state.watch("k/", Some(0), 10, NOW).unwrap(),
        Some(Watched::TooOld)
    );
    let head = token(state.watch("k/", None, 10, NOW).unwrap());
    assert_eq!(
        state.watch("k/", Some(head + 1), 10, NOW).unwrap(),
        Some(Watched::TooOld),
        "a token from the future"
    );
}

#[test]
fn a_held_watch_answers_when_a_change_lands_and_otherwise_at_its_hold() {
    let state = Arc::new(MemState::new(1 << 20));
    let head = token(state.watch("p/", None, 10, NOW).unwrap());
    let began = Instant::now();
    let empty = state
        .watch("p/", Some(head), 10, Duration::from_millis(100))
        .unwrap();
    assert!(began.elapsed() >= Duration::from_millis(100));
    assert_eq!(token(empty), head);

    let writer = {
        let state = Arc::clone(&state);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            state.create("q/other", b"").unwrap();
            thread::sleep(Duration::from_millis(50));
            state.create("p/a", b"").unwrap();
        })
    };
    let began = Instant::now();
    let woke = state
        .watch("p/", Some(head), 10, Duration::from_secs(30))
        .unwrap();
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "woken, not held out"
    );
    assert_eq!(
        keys(&woke),
        ["p/a"],
        "a change elsewhere does not answer it"
    );
    writer.join().unwrap();
}

#[test]
fn a_metered_store_counts_watches() {
    let counts = Arc::new(StateCounts::new("memory"));
    let state = MeteredState::new(Arc::new(MemState::new(1 << 20)), Arc::clone(&counts));
    state.watch("p/", None, 1, NOW).unwrap();
    state.watch("p/", Some(0), 1, NOW).unwrap();
    assert_eq!(counts.count(StateOp::Watch), 2);
    assert!(
        counts.json().ends_with(",\"watch\":2}"),
        "{}",
        counts.json()
    );
}
