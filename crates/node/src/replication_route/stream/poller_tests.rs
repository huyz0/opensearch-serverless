use std::sync::Arc;

use oss_meta::{LeaderBucket, commit_digest};
use oss_transport::actions::leader_poll::{Asked, LeaderPollResponse, Member};
use oss_types::settings::Snapshot;

use super::{MAX_BUCKETS, Polled, answer, stale};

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

#[test]
fn a_read_is_made_again_once_older_than_the_interval_or_of_other_settings() {
    let current = Arc::new(Snapshot::default());
    assert!(stale(None, &current, 5, 10), "never read");
    let read = (100, Arc::clone(&current));
    assert!(!stale(Some(&read), &current, 109, 10));
    assert!(stale(Some(&read), &current, 110, 10));
    let other = Arc::new(Snapshot::default());
    assert!(stale(Some(&read), &other, 101, 10), "other settings");
    // A clock that went back reads nothing.
    assert!(!stale(Some(&read), &current, 50, 10));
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
