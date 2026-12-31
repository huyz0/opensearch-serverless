use super::{rewritable, rewrite_in, same_run};
use crate::writer::migrate::follow::{self, Why};
use crate::writer::migrate::follow::{Follow, State};

#[test]
fn a_first_copy_taken_over_is_no_longer_its_starter_s_run() {
    let starter = Follow {
        follower: "copy".into(),
        follower_uuid: "Fu".into(),
        leader_alias: "east".into(),
        leader_index: "logs".into(),
        leader_uuid: "Lu".into(),
        leader_bucket: None,
        shards: 1,
        state: State::Bootstrapping,
        reason: None,
        reason_kind: None,
        epoch: 0,
        started_millis: 1,
        node: Some("n1".into()),
        ephemeral: Some("e1".into()),
        claimed_millis: None,
    };
    assert!(same_run(&starter, &starter));
    let taken = Follow {
        ephemeral: Some("e2".into()),
        ..starter.clone()
    };
    assert!(!same_run(&taken, &starter));
    let restarted = Follow {
        started_millis: 2,
        ..starter.clone()
    };
    assert!(!same_run(&restarted, &starter));
    let reclaimed = Follow {
        claimed_millis: Some(9),
        ..starter.clone()
    };
    assert!(!same_run(&reclaimed, &starter));
    // A pause and a resume fence every step held before them.
    let resumed = Follow {
        epoch: 2,
        ..starter.clone()
    };
    assert!(!same_run(&resumed, &starter));
    // Syncing, the follow is the same whoever copied it first.
    let syncing = Follow {
        state: State::Syncing,
        ..starter.clone()
    };
    let rewritten = Follow {
        node: None,
        ephemeral: None,
        ..syncing.clone()
    };
    assert!(same_run(&rewritten, &syncing));
}

#[test]
fn a_first_copy_rewrites_its_record_from_bootstrapping_only() {
    let starter = Follow {
        follower: "copy".into(),
        follower_uuid: "Fu".into(),
        leader_alias: "east".into(),
        leader_index: "logs".into(),
        leader_uuid: "Lu".into(),
        leader_bucket: None,
        shards: 1,
        state: State::Bootstrapping,
        reason: None,
        reason_kind: None,
        epoch: 0,
        started_millis: 1,
        node: Some("n1".into()),
        ephemeral: Some("e1".into()),
        claimed_millis: None,
    };
    assert!(rewritable(&starter, &starter));
    for state in [State::Syncing, State::Stopped, State::Failed] {
        let moved = Follow {
            state,
            ..starter.clone()
        };
        assert!(!rewritable(&moved, &starter), "{state:?}");
    }
    let taken = Follow {
        ephemeral: Some("e2".into()),
        ..starter.clone()
    };
    assert!(!rewritable(&taken, &starter));
}

#[test]
fn a_rewrite_after_a_conflict_keeps_what_the_other_write_moved() {
    let store = oss_blob::Emulator::new(1 << 20, 1);
    let held = Follow {
        follower: "copy".into(),
        follower_uuid: "Fu".into(),
        leader_alias: "east".into(),
        leader_index: "logs".into(),
        leader_uuid: "Lu".into(),
        leader_bucket: None,
        shards: 1,
        state: State::Syncing,
        reason: None,
        reason_kind: None,
        epoch: 0,
        started_millis: 1,
        node: Some("n1".into()),
        ephemeral: Some("e1".into()),
        claimed_millis: None,
    };
    let at = follow::create(&store, "", &held).unwrap().unwrap();
    // Another write moved a field a syncing follow's run does not fence.
    let other = Follow {
        node: Some("n2".into()),
        ..held.clone()
    };
    follow::swap(&store, "", at, &other).unwrap().unwrap();
    let reason = Some((Why::RetryingStore, "retrying".to_owned()));
    let written = rewrite_in(&store, "", (&held, at), State::Syncing, reason).unwrap();
    assert!(written.is_some());
    let (now, _) = follow::read(&store, "", "copy").unwrap().unwrap();
    assert_eq!(
        now.node.as_deref(),
        Some("n2"),
        "the stale copy wrote over it"
    );
    assert_eq!(now.reason_kind, Some(Why::RetryingStore));
    // A record a resume moved to a later epoch is not written.
    let (_, at2) = follow::read(&store, "", "copy").unwrap().unwrap();
    let resumed = Follow { epoch: 2, ..now };
    follow::swap(&store, "", at2, &resumed).unwrap().unwrap();
    assert_eq!(
        rewrite_in(&store, "", (&held, at2), State::Paused, None).unwrap(),
        None
    );
}
