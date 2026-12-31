use std::sync::atomic::Ordering;

use oss_stock_cluster_state::ClusterState;
use oss_stock_leader::{Leader, LeaderEffect, LeaderSettings, Limits, StateBudget, Unbounded};

use crate::leader_sim::{
    L, Setup, TERM, accepted, answers, handover, join, join_request, leader, peer, rust, settle,
};

/// Asks `node` to join and brings the request to the leader's tasks.
pub(crate) fn validated(l: &mut L, id: &str, call: u32) {
    assert!(
        l.join_request(join_request(&peer(id, false)), call, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
}

pub(crate) fn stepped_down(seen: &[LeaderEffect<u32>]) -> Option<&str> {
    seen.iter().find_map(|e| match e {
        LeaderEffect::SteppedDown { reason } => Some(reason.as_str()),
        _ => None,
    })
}

struct Full;

impl StateBudget for Full {
    fn reserve(&mut self, state: &ClusterState) -> Result<(), String> {
        Err(format!("no room for version {}", state.version))
    }

    fn release(&mut self, _version: i64) {}
}

#[test]
fn a_state_with_no_room_fails_its_batch_and_the_leader_goes_on() {
    let mut l = leader(Setup {
        budget: Box::new(Full),
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(
        answers(&seen),
        [(
            1,
            Err("FailedToCommit(\"no room to publish cluster state version [7]: no room for version 7\")".to_owned())
        )]
    );
    assert!(l.is_leading());
    assert_eq!(l.state().version, 6);
}

#[test]
fn a_failed_write_halts_and_fails_every_task() {
    let setup = Setup::default();
    let fail = std::sync::Arc::clone(&setup.fail);
    let mut l = leader(setup);
    fail.store(true, Ordering::Relaxed);
    validated(&mut l, "d1", 1);
    let seen = settle(&mut l, 0, &[]);
    let answered = answers(&seen);
    let [(1, Err(failure))] = answered.as_slice() else {
        panic!("{seen:?}");
    };
    assert!(
        failure.contains("failed to persist: disk full"),
        "{failure}"
    );
    assert!(seen.iter().any(
        |e| matches!(e, LeaderEffect::Halted { error } if error == "failed to persist: disk full")
    ));
    assert!(stepped_down(&seen).is_none());
    assert!(!l.is_leading());
    assert!(
        l.join_request(join_request(&peer("d2", false)), 2, 0)
            .is_err()
    );
    assert!(
        l.into_handback().is_none(),
        "the state in memory is not trusted"
    );
}

#[test]
fn a_failed_validation_refuses_the_join() {
    let mut l = leader(Setup::default());
    assert!(
        l.join_request(join_request(&peer("d1", false)), 3, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(
        l.join_validated(request, call, Err("bad state".to_owned()), 0)
            .is_ok()
    );
    let seen = settle(&mut l, 0, &[]);
    let answered = answers(&seen);
    let [(3, Err(failure))] = answered.as_slice() else {
        panic!("{seen:?}");
    };
    assert!(failure.contains("failure when sending a validation request to node: bad state"));
    assert_eq!(l.state().version, 6);
}

#[test]
fn a_publication_timing_out_before_its_commit_fails_and_steps_down() {
    let j1 = peer("j1", true);
    let mut l = leader(Setup {
        nodes: vec![j1.clone()],
        config: vec!["rust", "j1"],
        voters: vec![j1],
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["j1"]);
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    let answered = answers(&seen);
    let [(1, Err(failure))] = answered.as_slice() else {
        panic!("{seen:?}");
    };
    assert!(
        failure.contains("publication cancelled before committing: timed out after 30000ms"),
        "{failure}"
    );
    assert_eq!(stepped_down(&seen), Some("Publication.onCompletion(false)"));
}

#[test]
fn leader_checks_need_a_known_node_and_a_leader() {
    let d1 = peer("d1", false);
    let mut l = leader(Setup {
        nodes: vec![d1.clone()],
        ..Setup::default()
    });
    assert!(l.leader_check(&d1).is_ok());
    let mut restarted = d1.clone();
    restarted.ephemeral_id = "d1-again".to_owned();
    let removed = l.leader_check(&restarted).expect_err("another process");
    assert_eq!(
        removed.message,
        "rejecting leader check since [{d1}{d1}{d1-again}{10.0.0.1}{10.0.0.1:9449}{d}] has been removed from the cluster"
    );
    // A node being published to is known before the state is applied.
    validated(&mut l, "d2", 1);
    while l.poll().is_some() {}
    assert!(l.leader_check(&peer("d2", false)).is_ok());
    l.step_down("test");
    let gone = l.leader_check(&d1).expect_err("no longer leading");
    assert!(
        gone.message
            .ends_with("sent to a node that is no longer the cluster-manager")
    );
}

#[test]
fn stepping_down_fails_the_batch_in_flight_and_the_queued_ones() {
    let mut l = leader(Setup {
        nodes: vec![peer("d0", false)],
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["d0"]);
    validated(&mut l, "d2", 2);
    l.step_down("a later term");
    let seen = settle(&mut l, 0, &[]);
    let answered = answers(&seen);
    assert_eq!(answered.len(), 2, "{seen:?}");
    assert!(
        answered[0]
            .1
            .as_ref()
            .is_err_and(|e| e.contains("become candidate: a later term"))
    );
    assert_eq!(answered[1], (2, Err("NotClusterManager".to_owned())));
    assert_eq!(stepped_down(&seen), Some("a later term"));
    assert!(l.publishing(7).is_none());
    // A late answer or apply changes nothing.
    l.applied(7, 1);
    assert!(l.poll().is_none());
}

#[test]
fn a_failed_apply_fails_the_batch_and_stands_again() {
    let mut l = leader(Setup::default());
    validated(&mut l, "d1", 1);
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let mut vote = crate::leader_sim::vote(to);
                vote.term = TERM;
                l.publish_response(to, *version, accepted(TERM, *version, Some(vote)), 0);
            }
            LeaderEffect::Commit { to, version, .. } => l.commit_response(to, *version, Ok(()), 0),
            LeaderEffect::Apply { version, .. } => l.apply_failed(*version, "applier broke", 0),
            _ => {}
        }
        seen.push(effect);
    }
    assert_eq!(
        answers(&seen),
        [(1, Err("FailedToCommit(\"applier broke\")".to_owned()))]
    );
    assert_eq!(
        stepped_down(&seen),
        Some("clusterApplier#onNewClusterState")
    );
}

#[test]
fn a_hand_over_not_won_naming_another_manager_or_past_its_term_is_refused() {
    let new = |h| {
        Leader::<_, _, u32>::new(
            h,
            rust(),
            Limits {
                queued_tasks: 4,
                lag_checks: 4,
            },
            LeaderSettings::default(),
            Box::new(Unbounded),
            Box::new(crate::leader_sim::NoAllocation),
            Box::new(String::new),
        )
        .is_err()
    };
    let other = peer("other", true);
    assert!(!new(handover(&Setup::default())), "a sound hand-over leads");
    let mut h = handover(&Setup::default());
    let join = h
        .coordination
        .handle_start_join(&other, TERM + 1)
        .expect("a later term");
    h.last_join = Some(join);
    assert!(new(h), "not won");
    let mut h = handover(&Setup::default());
    h.max_term_seen = TERM + 1;
    assert!(new(h), "a later term seen");
    let h = handover(&Setup::default());
    assert!(
        Leader::<_, _, u32>::new(
            h,
            other,
            Limits {
                queued_tasks: 4,
                lag_checks: 4,
            },
            LeaderSettings::default(),
            Box::new(Unbounded),
            Box::new(crate::leader_sim::NoAllocation),
            Box::new(String::new),
        )
        .is_err(),
        "another manager"
    );
}

#[test]
fn the_publish_timeout_follows_the_settings_and_idle_wakes_nothing() {
    let mut l = leader(Setup {
        nodes: vec![peer("d0", false)],
        ..Setup::default()
    });
    assert_eq!(l.next_wake_ms(), None);
    l.set_settings(LeaderSettings {
        publish_timeout_ms: 500,
        ..LeaderSettings::default()
    });
    let _ = join(&mut l, &peer("d1", false), 1, 100);
    let seen = {
        validated(&mut l, "d2", 2);
        settle(&mut l, 100, &["d0"])
    };
    assert!(answers(&seen).is_empty());
    // Its round started at 0.
    assert_eq!(l.next_wake_ms(), Some(500));
}

#[test]
fn a_failed_write_of_the_abdication_vote_halts() {
    let setup = Setup::default();
    let fail = std::sync::Arc::clone(&setup.fail);
    let mut l = leader(setup);
    let j1 = peer("j1", true);
    assert!(l.join_request(join_request(&j1), 1, 0).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let mut vote = crate::leader_sim::vote(to);
                vote.term = TERM;
                l.publish_response(to, *version, accepted(TERM, *version, Some(vote)), 0);
            }
            LeaderEffect::Commit { to, version, .. } => l.commit_response(to, *version, Ok(()), 0),
            LeaderEffect::Apply { version, .. } => {
                // Applied wrongly first: nothing moves.
                l.applied(version + 1, 0);
                fail.store(true, Ordering::Relaxed);
                l.applied(*version, 0);
            }
            _ => {}
        }
        seen.push(effect);
    }
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert!(
        seen.iter()
            .any(|e| matches!(e, LeaderEffect::Halted { .. }))
    );
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, LeaderEffect::Abdicated { .. }))
    );
    l.wake(1_000_000);
    assert!(l.poll().is_none(), "a halted leader does nothing");
}

#[test]
fn a_validation_answered_after_stepping_down_comes_back() {
    let mut l = leader(Setup::default());
    assert!(
        l.join_request(join_request(&peer("d1", false)), 5, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    l.step_down("test");
    assert!(matches!(
        l.join_validated(request, call, Ok(()), 0),
        Err((_, 5))
    ));
    let back = l.into_handback().expect("not halted");
    assert!(back.coordination.election_won());
}

#[test]
fn the_hand_over_peers_stay_known() {
    let mut h = handover(&Setup::default());
    h.discovered = vec![peer("j9", true)];
    let Ok(l) = Leader::<_, _, u32>::new(
        h,
        rust(),
        Limits {
            queued_tasks: 4,
            lag_checks: 4,
        },
        LeaderSettings::default(),
        Box::new(Unbounded),
        Box::new(crate::leader_sim::NoAllocation),
        Box::new(String::new),
    ) else {
        panic!("leads");
    };
    assert_eq!(l.discovered()[0].id, "j9");
}

#[test]
fn a_halt_fails_the_queued_tasks_too_and_answers_first() {
    let setup = Setup {
        nodes: vec![peer("d0", false)],
        ..Setup::default()
    };
    let fail = std::sync::Arc::clone(&setup.fail);
    let mut l = leader(setup);
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["d0"]);
    validated(&mut l, "d2", 2);
    l.wake(30_000);
    fail.store(true, Ordering::Relaxed);
    let seen = settle(&mut l, 30_000, &[]);
    let answered = answers(&seen);
    assert_eq!(answered.len(), 2, "{seen:?}");
    assert!(
        answered[1]
            .1
            .as_ref()
            .is_err_and(|e| e.contains("disk full")),
        "{answered:?}"
    );
    let halted = seen
        .iter()
        .position(|e| matches!(e, LeaderEffect::Halted { .. }));
    let last_answer = seen
        .iter()
        .rposition(|e| matches!(e, LeaderEffect::JoinAnswer { .. }));
    assert!(
        halted.is_some() && last_answer < halted,
        "answers come first"
    );
}
