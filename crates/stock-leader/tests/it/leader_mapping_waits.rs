//! The mapping updates' waits: time-outs in the queue, publications that
//! fail before or after their commit, batches that mix a change with no
//! change, and the bounds on waits and queued bytes.

use oss_stock_leader::{
    LeaderEffect, MAX_QUEUED_SOURCE_BYTES, MappingFailure, SendFailure, TaskFailure,
};
use oss_stock_wire::common::TimeValue;

use crate::leader_mapping::{FIELD_A, FIELD_B, answers, auto_put, indexed, mapped};
use crate::leader_sim::{L, Setup, accepted, leader, peer, settle};

/// Polls every effect as [`settle`] does, the leader's own apply failing.
fn apply_fails(l: &mut L) -> Vec<LeaderEffect<u32>> {
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let term = l.coordination().current_term();
                l.publish_response(to, *version, accepted(term, *version, None), 0);
            }
            LeaderEffect::Commit { to, version, .. } => l.commit_response(to, *version, Ok(()), 0),
            LeaderEffect::Apply { version, .. } => l.apply_failed(*version, "boom", 0),
            _ => {}
        }
        seen.push(effect);
    }
    seen
}

#[test]
fn a_task_past_its_manager_timeout_fails_timed_out() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    // d1 never answers: the round stays in flight and the next one queues.
    let _ = settle(&mut l, 0, &["d1"]);
    let mut queued = auto_put(FIELD_B, 5_000);
    queued.cluster_manager_timeout = TimeValue::millis(1_000);
    l.auto_put_mapping(queued, 2, 0);
    // A negative time-out, in any unit, is none.
    let mut endless = auto_put(FIELD_B, 5_000);
    endless.cluster_manager_timeout = TimeValue {
        duration: -1,
        unit: 0,
    };
    l.auto_put_mapping(endless, 3, 0);
    l.wake(999);
    assert!(answers(&settle(&mut l, 999, &["d1"])).is_empty());
    l.wake(1_000);
    assert_eq!(
        answers(&settle(&mut l, 1_000, &["d1"])),
        [(
            2,
            Err(MappingFailure::Task(TaskFailure::TimedOut {
                timeout_ms: 1_000
            }))
        )]
    );
    assert_eq!(l.next_wake_ms(), Some(5_000), "the first still waits on d1");
}

#[test]
fn a_failure_after_the_commit_leaves_the_answer_to_the_acks() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    let got = answers(&apply_fails(&mut l));
    assert_eq!(
        got,
        [(1, Ok(false))],
        "the Java only logs it: not acknowledged"
    );
}

#[test]
fn a_publication_failing_before_its_commit_fails_to_commit() {
    let j1 = peer("j1", true);
    let j2 = peer("j2", true);
    let mut l = leader(Setup {
        nodes: vec![j1.clone(), j2.clone()],
        config: vec!["rust", "j1", "j2"],
        voters: vec![j1.clone()],
        edit: indexed,
        ..Setup::default()
    });
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    // Neither voter answers: no quorum, no commit.
    let _ = settle(&mut l, 0, &["j1", "j2"]);
    for node in [&j1, &j2] {
        l.publish_failed(node, 7, SendFailure::Other("gone".to_owned()), 1);
    }
    let got = answers(&settle(&mut l, 1, &[]));
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        matches!(
            got[0],
            (1, Err(MappingFailure::Task(TaskFailure::FailedToCommit(_))))
        ),
        "{got:?}"
    );
}

#[test]
fn an_unchanged_task_beside_a_change_waits_for_the_acks() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    // Queued behind the first round, both run in one batch that publishes.
    l.auto_put_mapping(auto_put(FIELD_A, 0), 2, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 3, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.contains(&(2, Ok(false))), "no time left: {got:?}");
    assert!(got.contains(&(3, Ok(false))), "{got:?}");
}

fn refused(got: &[(u32, Result<bool, MappingFailure>)], call: u32) -> bool {
    got.iter().any(|(c, r)| {
        *c == call && matches!(r, Err(MappingFailure::Task(TaskFailure::FailedToCommit(_))))
    })
}

#[test]
fn published_waits_count_against_the_queue_bound() {
    let mut l = mapped(indexed, 2);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    let _ = settle(&mut l, 0, &["d1"]);
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 2, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 3, 0);
    let got = answers(&settle(&mut l, 0, &["d1"]));
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(refused(&got, 3), "one published, one queued: {got:?}");
}

#[test]
fn queued_sources_are_bounded_in_bytes() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    // The first round is in flight, unanswered: the rest queue.
    let half = "x".repeat(MAX_QUEUED_SOURCE_BYTES / 2);
    l.auto_put_mapping(auto_put(&half, 0), 2, 0);
    l.auto_put_mapping(auto_put(&half, 0), 3, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 4, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    assert!(refused(&got, 4), "past the budget by one update: {got:?}");
    assert!(!refused(&got, 3), "at the budget: {got:?}");
    // Run, they free the budget.
    l.auto_put_mapping(auto_put(FIELD_B, 0), 5, 0);
    assert_eq!(answers(&settle(&mut l, 0, &[])), [(5, Ok(false))]);
}

fn throttled_at_one(s: &mut oss_stock_cluster_state::ClusterState) {
    indexed(s);
    let key = "cluster_manager.throttling.thresholds.put-mapping.value";
    crate::leader_mapping::setting(&mut s.metadata.persistent_settings, key, "1");
}

#[test]
fn the_throttler_counts_queued_tasks_only() {
    let mut l = mapped(throttled_at_one, 16);
    // Published and waiting on d1: ran, so not counted.
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    let _ = settle(&mut l, 0, &["d1"]);
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 2, 0);
    assert!(
        answers(&settle(&mut l, 0, &["d1"])).is_empty(),
        "one queued"
    );
    // The first answered at its deadline; the second still counts.
    l.wake(5_000);
    assert_eq!(answers(&settle(&mut l, 5_000, &["d1"])), [(1, Ok(false))]);
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 3, 5_000);
    let got = answers(&settle(&mut l, 5_000, &["d1"]));
    assert!(
        matches!(
            got.as_slice(),
            [(3, Err(MappingFailure::Task(TaskFailure::Exception { exception, .. })))]
                if *exception == "ClusterManagerThrottlingException"
        ),
        "{got:?}"
    );
}
