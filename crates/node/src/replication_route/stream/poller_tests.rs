use std::sync::Arc;

use oss_meta::{LeaderBucket, commit_digest};
use oss_transport::actions::leader_poll::{Asked, LeaderPollResponse, Member};
use oss_types::settings::Snapshot;

use oss_transport::actions::leader_poll::LeaderPollRequest;
use oss_transport::stream::TaskId;

use super::{
    Cached, Kept, MAX_ASKED, MAX_BUCKETS, MIN_REREAD_MILLIS, Polled, Wait, answer, from_read,
    must_read, refusal, take,
};
use crate::doc_route::scratch::Detached;

/// A commit at `term`, with no files.
fn commit(term: u64) -> Vec<u8> {
    oss_format::encode_manifest(term, None, &[], -1, -1).unwrap()
}

/// Bucket `b1`'s manifest at `generation`: `Lu1` at term 1, `Lu2` at term
/// 2, `Lu3` with no commit yet, and `Bad` whose commit is not one.
fn bucket(generation: u64) -> LeaderBucket {
    let member = |name: &str, commit: Option<Vec<u8>>| match commit {
        Some(c) => format!(
            "{{\"index\":\"{name}\",\"version\":1,\"commit\":{}}}",
            String::from_utf8(c).unwrap()
        ),
        None => format!("{{\"index\":\"{name}\",\"version\":0}}"),
    };
    let json = format!(
        "{{\"bucket\":\"b1\",\"term\":1,\"members\":{{\"Lu1\":{},\"Lu2\":{},\"Lu3\":{},\"Bad\":{{\"index\":\"bad\",\"version\":1,\"commit\":{{\"term\":\"x\"}}}}}}}}",
        member("one", Some(commit(1))),
        member("two", Some(commit(2))),
        member("three", None),
    );
    LeaderBucket::of(json.as_bytes(), generation).unwrap()
}

fn asked(uuid: &str, seen: Option<&[u8]>) -> Asked {
    Asked {
        uuid: uuid.to_owned(),
        seen: seen.map(commit_digest),
    }
}

#[test]
fn an_answer_names_only_members_whose_commit_moved() {
    let read = bucket(9);
    let asks = [
        asked("Lu1", Some(&commit(1))),
        asked("Lu2", Some(&commit(1))),
        asked("Lu3", None),
        asked("Gone", None),
        asked("Bad", None),
    ];
    let LeaderPollResponse::Changed {
        generation,
        members,
    } = answer(Some(&read), "b1", &asks, 1 << 20)
    else {
        panic!("answered");
    };
    assert_eq!(generation, 9);
    let uuids: Vec<&str> = members.iter().map(|(u, _)| u.as_str()).collect();
    // Lu1's commit is the one seen: it is left out.
    assert_eq!(uuids, ["Lu2", "Lu3", "Gone", "Bad"]);
    assert_eq!(members[0].1, Member::Commit(commit(2)));
    assert_eq!(members[1].1, Member::NoCommit);
    assert_eq!(members[2].1, Member::NotAMember);
    assert!(matches!(members[3].1, Member::Unreadable(_)), "{members:?}");
}

#[test]
fn a_manifest_of_another_bucket_names_no_member() {
    let read = bucket(3);
    let LeaderPollResponse::Changed { members, .. } =
        answer(Some(&read), "b2", &[asked("Lu1", None)], 1 << 20)
    else {
        panic!("answered");
    };
    assert_eq!(members, [("Lu1".to_owned(), Member::NotAMember)]);
}

#[test]
fn a_bucket_with_no_manifest_has_no_commits() {
    let LeaderPollResponse::Changed {
        generation,
        members,
    } = answer(None, "b1", &[asked("Lu1", Some(&commit(1)))], 1 << 20)
    else {
        panic!("answered");
    };
    assert_eq!(generation, 0);
    assert_eq!(members, [("Lu1".to_owned(), Member::NoCommit)]);
}

#[test]
fn commits_past_the_cap_send_the_asker_to_read_itself() {
    let read = bucket(1);
    let asks = [asked("Lu1", None), asked("Lu2", None)];
    let both = commit(1).len() + commit(2).len();
    // Exactly at the cap both are answered.
    assert!(matches!(
        answer(Some(&read), "b1", &asks, both),
        LeaderPollResponse::Changed { .. }
    ));
    assert!(matches!(
        answer(Some(&read), "b1", &asks, both - 1),
        LeaderPollResponse::ReadYourself(_)
    ));
}

/// A read of `bucket(generation)` made at `at` under `snapshot`.
fn cached(at: u64, snapshot: &Arc<Snapshot>, generation: Option<u64>) -> Cached {
    let config = oss_mem::BudgetConfig::new(1 << 20);
    let found = generation.map(|g| {
        Arc::new(Kept {
            bucket: bucket(g),
            _kept: Detached::new(oss_mem::MemoryBudget::new(&config)),
            over_cap: std::sync::atomic::AtomicBool::new(false),
        })
    });
    Cached {
        read: Some((at, Arc::clone(snapshot))),
        found: Ok(found),
    }
}

/// `cached` with its read marked as one whose answer passed the cap.
fn over_cap(cached: Cached) -> Cached {
    if let Ok(Some(kept)) = &cached.found {
        kept.over_cap
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    cached
}

#[test]
fn a_read_is_made_again_once_older_than_the_interval_or_of_other_settings() {
    let current = Arc::new(Snapshot::default());
    assert!(
        must_read(&Cached::default(), &current, 5, (10, 0)),
        "never read"
    );
    let read = cached(100, &current, Some(3));
    assert!(!must_read(&read, &current, 109, (10, 0)));
    assert!(must_read(&read, &current, 110, (10, 0)));
    let other = Arc::new(Snapshot::default());
    assert!(must_read(&read, &other, 101, (10, 0)), "other settings");
    // A clock that went back reads nothing.
    assert!(!must_read(&read, &current, 50, (10, 0)));
}

#[test]
fn a_read_older_than_the_askers_is_made_again_at_most_once_a_second() {
    let current = Arc::new(Snapshot::default());
    let poll = 60_000;
    let read = cached(100, &current, Some(3));
    let fresh = 100 + MIN_REREAD_MILLIS - 1;
    let old = 100 + MIN_REREAD_MILLIS;
    // The asker saw generation 3 or older: nothing to read.
    assert!(!must_read(&read, &current, old, (poll, 3)));
    // It saw generation 4: read again, once the read is a second old.
    assert!(!must_read(&read, &current, fresh, (poll, 4)));
    assert!(must_read(&read, &current, old, (poll, 4)));
    // A bucket with no manifest is behind any generation seen.
    let none = cached(100, &current, None);
    assert!(must_read(&none, &current, old, (poll, 1)));
    assert!(!must_read(&none, &current, old, (poll, 0)));
    // A read whose answer passed the cap is not read again for askers that
    // then read for themselves.
    let capped = over_cap(cached(100, &current, Some(3)));
    assert!(!must_read(&capped, &current, old, (poll, 4)));
    assert!(must_read(&capped, &current, 100 + poll, (poll, 4)));
    // A failed read is kept for the interval whatever the asker saw.
    let failed = Cached {
        read: Some((100, Arc::clone(&current))),
        found: Err("down".to_owned()),
    };
    assert!(!must_read(&failed, &current, old, (poll, 9)));
}

fn ask_of(bucket: &str, members: usize, min_generation: u64) -> LeaderPollRequest {
    LeaderPollRequest {
        parent: TaskId::default(),
        alias: "east".to_owned(),
        bucket: bucket.to_owned(),
        members: (0..members)
            .map(|n| asked(&format!("Lu{n}"), None))
            .collect(),
        min_generation,
    }
}

#[test]
fn an_answer_from_a_read_older_than_the_askers_sends_it_to_read() {
    let read = bucket(5);
    let at = |floor| from_read(Some(&read), &ask_of("b1", 1, floor));
    assert!(matches!(
        at(5),
        LeaderPollResponse::Changed { generation: 5, .. }
    ));
    assert!(matches!(at(6), LeaderPollResponse::ReadYourself(_)));
    assert!(matches!(
        from_read(None, &ask_of("b1", 1, 1)),
        LeaderPollResponse::ReadYourself(_)
    ));
}

#[test]
fn an_ask_the_poller_cannot_answer_is_refused_before_any_read() {
    assert!(refusal(&ask_of("b1", MAX_ASKED, 0), true).is_ok());
    assert!(refusal(&ask_of("b1", 1, 0), false).is_err(), "off");
    assert!(refusal(&ask_of("b1", MAX_ASKED + 1, 0), true).is_err());
    assert!(refusal(&ask_of("../x", 1, 0), true).is_err());
    assert!(refusal(&ask_of("", 1, 0), true).is_err());
}

#[test]
fn a_bucket_not_asked_about_for_the_idle_time_is_dropped() {
    let polled = Polled::default();
    let key = |b: &str| ("lead".to_owned(), b.to_owned());
    let first = polled.slot(key("b1"), 0, 100).unwrap();
    let again = polled.slot(key("b1"), 100, 100).unwrap();
    assert!(Arc::ptr_eq(&first, &again), "kept within the idle time");
    polled.slot(key("b2"), 150, 100).unwrap();
    assert_eq!(polled.len(), 2);
    // b1 was last asked at 100: dropped past 200, b2 kept.
    polled.slot(key("b2"), 201, 100).unwrap();
    assert_eq!(polled.len(), 1);
    let fresh = polled.slot(key("b1"), 201, 100).unwrap();
    assert!(!Arc::ptr_eq(&first, &fresh), "read again from nothing");
    // With no ask, the worker's round drops them.
    polled.prune(301, 100);
    assert_eq!(polled.len(), 2);
    polled.prune(302, 100);
    assert_eq!(polled.len(), 0);
}

#[test]
fn the_poller_keeps_at_most_its_most_buckets() {
    let polled = Polled::default();
    for b in 0..MAX_BUCKETS {
        assert!(
            polled
                .slot(("lead".to_owned(), b.to_string()), 0, 10)
                .is_some()
        );
    }
    assert!(
        polled
            .slot(("lead".to_owned(), "over".to_owned()), 0, 10)
            .is_none()
    );
    // A bucket already kept is still answered.
    assert!(
        polled
            .slot(("lead".to_owned(), "0".to_owned()), 1, 10)
            .is_some()
    );
    // Once the others go idle, room is made.
    assert!(
        polled
            .slot(("lead".to_owned(), "over".to_owned()), 20, 10)
            .is_some()
    );
}

#[test]
fn only_the_pollers_own_ask_waits_for_a_read_in_flight() {
    use std::sync::Mutex;
    use std::time::Duration;

    let cached = Arc::new(Mutex::new(Cached::default()));
    // Free: either ask takes it at once.
    assert!(take(&cached, Wait::Never).is_some());
    assert!(take(&cached, Wait::ForRead).is_some());

    // Another ask is reading: a transport worker is turned away at once.
    let reading = cached.lock().unwrap();
    assert!(take(&cached, Wait::Never).is_none());

    // The poller's own ask waits for that read and then sees what it found.
    let waiting = Arc::clone(&cached);
    let own = std::thread::spawn(move || take(&waiting, Wait::ForRead).map(|c| c.read.is_some()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !own.is_finished(),
        "the own ask waits while the read is in flight"
    );
    let mut reading = reading;
    reading.read = Some((7, Arc::new(Snapshot::default())));
    drop(reading);
    assert_eq!(own.join().unwrap(), Some(true));
}
