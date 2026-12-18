//! The change feed of one replica fed by hand (docs/specs/ebs-state-role
//! AC-27); the group is held to account by the simulation's feed check.

use super::tests::{reply, single, sync_all};
use super::*;
use crate::command::{Change, Reply};
use oss_blob::SwapOutcome;

fn put(r: &mut Raft, req: u64, key: &str) -> u64 {
    let op = Op::Create {
        key: key.into(),
        value: b"v".to_vec(),
        rand: req,
    };
    match reply(&sync_all(r, Input::Propose { req, op }), req) {
        Some(Reply::Swap(SwapOutcome::Applied(g))) => g,
        other => panic!("{other:?}"),
    }
}

fn changes(r: &mut Raft, req: u64, after: u64, prefix: &str, max: usize) -> Reply {
    let query = Query::Changes {
        after,
        prefix: prefix.into(),
        max,
    };
    reply(&sync_all(r, Input::Read { req, query }), req).expect("answered")
}

#[test]
fn changes_come_in_order_with_what_applied_and_a_resume_token() {
    let mut r = single();
    let g = put(&mut r, 1, "a/1");
    // A create that conflicts changes nothing, so it is not in the feed.
    let again = Op::Create {
        key: "a/1".into(),
        value: b"w".to_vec(),
        rand: 5,
    };
    sync_all(&mut r, Input::Propose { req: 2, op: again });
    put(&mut r, 3, "b/1");
    let del = Op::Delete {
        key: "a/1".into(),
        expected: g,
    };
    sync_all(&mut r, Input::Propose { req: 4, op: del });
    let Reply::Changes { events, token } = changes(&mut r, 5, 0, "", 100) else {
        panic!("changes");
    };
    let keys: Vec<(&str, bool)> = events
        .iter()
        .map(|c: &Change| (c.key.as_str(), c.generation.is_some()))
        .collect();
    assert_eq!(keys, [("a/1", true), ("b/1", true), ("a/1", false)]);
    assert!(events.windows(2).all(|w| w[0].index < w[1].index));
    assert_eq!(token, r.applied_index());
    // Resuming from the token finds nothing new.
    let Reply::Changes { events, .. } = changes(&mut r, 6, token, "", 100) else {
        panic!("changes");
    };
    assert!(events.is_empty());
}

#[test]
fn a_prefix_filters_and_a_full_page_resumes_after_its_last_change() {
    let mut r = single();
    for (i, k) in ["a/1", "b/1", "a/2", "a/3"].iter().enumerate() {
        put(&mut r, u64::try_from(i).unwrap().saturating_add(1), k);
    }
    let Reply::Changes { events, token } = changes(&mut r, 10, 0, "a/", 2) else {
        panic!("changes");
    };
    assert_eq!(events.len(), 2);
    assert_eq!(token, events[1].index);
    let Reply::Changes {
        events: rest,
        token,
    } = changes(&mut r, 11, token, "a/", 2)
    else {
        panic!("changes");
    };
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].key, "a/3");
    assert_eq!(token, r.applied_index());
}

#[test]
fn a_token_older_than_the_kept_changes_is_too_old_and_the_newest_are_kept() {
    let cfg = Config {
        feed_events: 3,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    for i in 0..6_u64 {
        put(&mut r, i.saturating_add(1), &format!("k/{i}"));
    }
    assert_eq!(changes(&mut r, 20, 0, "", 10), Reply::TooOld);
    let from = r.applied_index().saturating_sub(3);
    let Reply::Changes { events, .. } = changes(&mut r, 21, from, "", 10) else {
        panic!("changes");
    };
    let keys: Vec<&str> = events.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["k/3", "k/4", "k/5"]);
}

#[test]
fn a_reader_that_lists_after_too_old_resumes_from_its_head_and_misses_nothing() {
    let cfg = Config {
        feed_events: 2,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    put(&mut r, 1, "k/0");
    put(&mut r, 2, "k/1");
    put(&mut r, 3, "k/2");
    assert_eq!(changes(&mut r, 10, 0, "", 10), Reply::TooOld);
    let Reply::Changes { token: head, .. } = changes(&mut r, 11, 0, "", 0) else {
        panic!("head");
    };
    assert_eq!(head, r.applied_index());
    // The list happens here; a write lands after the head and before the resume.
    put(&mut r, 4, "k/3");
    let Reply::Changes { events, .. } = changes(&mut r, 12, head, "", 10) else {
        panic!("changes");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].key, "k/3");
}

#[test]
fn a_token_from_the_future_is_too_old_not_echoed() {
    let mut r = single();
    put(&mut r, 1, "a");
    let ahead = r.applied_index().saturating_add(5);
    assert_eq!(changes(&mut r, 2, ahead, "", 10), Reply::TooOld);
}

fn watch(r: &mut Raft, req: u64, after: Option<u64>, prefix: &str, max: usize) -> Reply {
    let query = Query::Watch {
        after,
        prefix: prefix.into(),
        max,
        hold_ms: 1_000,
    };
    reply(&sync_all(r, Input::Read { req, query }), req).expect("answered")
}

#[test]
fn a_watch_takes_the_head_then_says_whether_its_page_was_cut() {
    let mut r = single();
    let Reply::Watched {
        events,
        token: head,
        more,
    } = watch(&mut r, 1, None, "a/", 10)
    else {
        panic!("head");
    };
    assert!(events.is_empty() && !more);
    assert_eq!(head, r.applied_index());
    for (i, k) in ["a/1", "b/1", "a/2", "a/3"].iter().enumerate() {
        put(&mut r, u64::try_from(i).unwrap().saturating_add(2), k);
    }
    let Reply::Watched {
        events,
        token,
        more,
    } = watch(&mut r, 10, Some(head), "a/", 2)
    else {
        panic!("watch");
    };
    assert!(more, "two of three changes is a cut page");
    assert_eq!(token, events[1].index);
    let Reply::Watched {
        events,
        token,
        more,
    } = watch(&mut r, 11, Some(token), "a/", 2)
    else {
        panic!("watch");
    };
    assert!(!more);
    assert_eq!(events.len(), 1);
    assert_eq!(token, r.applied_index());
    // The local read the node repeats while it holds a watch is the same.
    assert_eq!(
        r.watched(token, "a/", 2),
        Reply::Watched {
            events: Vec::new(),
            token,
            more: false,
        }
    );
    assert_eq!(r.watched(token.saturating_add(1), "a/", 2), Reply::TooOld);
}

#[test]
fn a_watch_on_a_prefix_the_range_does_not_wholly_serve_is_too_old() {
    let mut r = single();
    let init = Op::Range(crate::range::RangeOp::Init {
        start: "b/".into(),
        end: Some("d/x".into()),
    });
    sync_all(&mut r, Input::Propose { req: 1, op: init });
    let at = r.applied_index();
    assert!(r.kv.range().bounded);
    // Wholly inside.
    assert!(matches!(r.watched(at, "b/", 5), Reply::Watched { .. }));
    assert!(matches!(r.watched(at, "c", 5), Reply::Watched { .. }));
    // Starts before the range, runs past its end, or takes the whole space.
    assert_eq!(r.watched(at, "a", 5), Reply::TooOld);
    assert_eq!(r.watched(at, "b", 5), Reply::TooOld);
    assert_eq!(r.watched(at, "d/", 5), Reply::TooOld);
    assert_eq!(r.watched(at, "", 5), Reply::TooOld);
}

#[test]
fn changed_since_names_every_key_after_a_token_or_says_some_are_gone() {
    let cfg = Config {
        feed_events: 2,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    let from = r.applied_index();
    put(&mut r, 1, "a/1");
    put(&mut r, 2, "b/1");
    let mut keys = Vec::new();
    assert!(r.changed_since(from, &mut |k| keys.push(k.to_owned())));
    assert_eq!(keys, ["a/1", "b/1"]);
    put(&mut r, 3, "c/1");
    assert!(!r.changed_since(from, &mut |_| panic!("nothing is named")));
    assert!(!r.changed_since(r.applied_index().saturating_add(1), &mut |_| {}));
}
