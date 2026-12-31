use oss_stock_leader::LeaderEffect;

use crate::leader_sim::{
    Setup, TERM, answers, config, join, join_request, leader, peer, rust_peer, settle,
};

#[test]
fn a_data_node_is_validated_published_applied_then_answered() {
    let mut l = leader(Setup::default());
    let d1 = peer("d1", false);
    assert!(l.join_request(join_request(&d1), 7, 0).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("the joiner validates the state first");
    };
    assert_eq!(call, 7);
    assert!(l.poll().is_none(), "nothing runs before the validation");
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let seen = settle(&mut l, 0, &[]);
    let publish: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::Publish { to, version, .. } => Some((to.id.as_str(), *version)),
            _ => None,
        })
        .collect();
    assert_eq!(publish, [("d1", 7)], "its own node is handled in place");
    assert_eq!(answers(&seen), [(7, Ok(()))]);
    let apply = seen
        .iter()
        .position(|e| matches!(e, LeaderEffect::Apply { version: 7, .. }));
    let answered = seen
        .iter()
        .position(|e| matches!(e, LeaderEffect::JoinAnswer { .. }));
    assert!(apply < answered, "answered once applied: {seen:?}");
    let state = l.state();
    assert_eq!((state.version, state.metadata.coordination.term), (7, TERM));
    assert!(state.nodes.nodes.contains_key("d1"));
    assert_eq!(l.coordination().last_accepted().version, 7);
    assert!(l.is_leading());
}

#[test]
fn a_java_node_that_can_win_takes_the_role_once_it_applied() {
    let mut l = leader(Setup {
        nodes: vec![peer("d0", false)],
        ..Setup::default()
    });
    let j1 = peer("j1", true);
    let seen = join(&mut l, &j1, 1, 0);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    let after = seen
        .iter()
        .skip_while(|e| !matches!(e, LeaderEffect::Apply { .. }))
        .filter(|e| !matches!(e, LeaderEffect::JoinAnswer { .. }))
        .map(|e| match e {
            LeaderEffect::Apply { .. } => "apply".to_owned(),
            LeaderEffect::Join { to, join } => format!("vote {} {}", to.id, join.term),
            LeaderEffect::StartJoin { to, request } => {
                format!(
                    "start-join {} {} {}",
                    to.id, request.source.id, request.term
                )
            }
            LeaderEffect::Abdicated { to, term } => format!("abdicated {} {term}", to.id),
            LeaderEffect::SteppedDown { reason } => format!("down {reason}"),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        after,
        [
            "apply",
            "vote j1 3",
            "start-join j1 j1 3",
            "start-join d0 j1 3",
            "abdicated j1 3",
            "down after abdicating to {j1}{j1}{j1-eph}{10.0.0.1}{10.0.0.1:9455}{dm}",
        ]
    );
    assert!(!l.is_leading());
    assert!(!l.is_idle(), "one that no longer leads is never idle");
    let back = l.into_handback().expect("not halted");
    assert_eq!(back.coordination.current_term(), 3);
    let last = back.last_join.expect("its vote for j1");
    assert_eq!((last.target.id.as_str(), last.term), ("j1", 3));
    assert_eq!(back.max_term_seen, 3);
}

#[test]
fn with_no_java_target_the_configuration_grows_to_the_rust_voters() {
    let mut l = leader(Setup::default());
    let r2 = rust_peer("r2");
    let r3 = rust_peer("r3");
    let seen = join(&mut l, &r2, 2, 0);
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, LeaderEffect::Abdicated { .. }))
    );
    assert_eq!(
        l.state().metadata.coordination.last_accepted,
        config(&["rust"])
    );
    let seen = join(&mut l, &r3, 3, 0);
    assert_eq!(answers(&seen), [(3, Ok(()))]);
    let state = l.state();
    assert_eq!(state.version, 9, "the join, then the reconfiguration");
    let wanted = config(&["r2", "r3", "rust"]);
    let mut accepted = state
        .metadata
        .coordination
        .last_accepted
        .as_slice()
        .to_vec();
    accepted.sort_unstable();
    assert_eq!(accepted, wanted.as_slice());
    assert_eq!(
        l.coordination()
            .last_committed_configuration()
            .as_slice()
            .len(),
        3,
        "committed once applied"
    );
    assert!(l.is_leading());
}

#[test]
fn a_rust_manager_joiner_is_no_abdication_target() {
    let mut l = leader(Setup::default());
    let seen = join(&mut l, &rust_peer("r2"), 1, 0);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert!(l.is_leading());
}

#[test]
fn a_publication_without_a_quorum_fails_its_batch_and_steps_down() {
    let j1 = peer("j1", true);
    let j2 = peer("j2", true);
    let mut l = leader(Setup {
        nodes: vec![j1.clone(), j2.clone()],
        config: vec!["rust", "j1", "j2"],
        voters: vec![j1.clone()],
        ..Setup::default()
    });
    let d1 = peer("d1", false);
    assert!(l.join_request(join_request(&d1), 4, 0).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let seen = settle(&mut l, 0, &["j1", "j2", "d1"]);
    assert!(l.publishing(7).is_some());
    assert_eq!(l.next_wake_ms(), Some(30_000));
    assert!(answers(&seen).is_empty());
    l.publish_failed(
        &j1,
        7,
        oss_stock_leader::SendFailure::Other("gone".to_owned()),
        1,
    );
    l.publish_failed(
        &j2,
        7,
        oss_stock_leader::SendFailure::Other("gone".to_owned()),
        1,
    );
    let seen = settle(&mut l, 1, &[]);
    let answered = answers(&seen);
    let [(4, Err(failure))] = answered.as_slice() else {
        panic!("the batch fails: {seen:?}");
    };
    assert!(
        failure.starts_with("FailedToCommit(\"publication failed"),
        "{failure}"
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, LeaderEffect::SteppedDown { reason } if reason == "Publication.onCompletion(false)"))
    );
    assert!(!l.is_leading());
    assert_eq!(l.next_wake_ms(), None);
}

#[test]
fn a_publication_past_its_timeout_after_the_commit_is_applied() {
    let mut l = leader(Setup::default());
    let d1 = peer("d1", false);
    assert!(l.join_request(join_request(&d1), 4, 0).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let seen = settle(&mut l, 0, &["d1"]);
    assert!(answers(&seen).is_empty(), "waits for d1");
    l.wake(29_999);
    assert!(l.poll().is_none());
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert_eq!(answers(&seen), [(4, Ok(()))]);
    assert_eq!(l.state().version, 7);
    // d1 answers late: the finished publication still counts it.
    let (state, previous) = l.publishing(7).expect("d1 is still in it");
    assert_eq!((state.version, previous.version), (7, 6));
    let term = l.coordination().current_term();
    l.publish_response(
        &d1,
        7,
        crate::leader_sim::accepted(term, 7, Some(crate::leader_sim::vote(&d1))),
        30_001,
    );
    let seen = settle(&mut l, 30_001, &[]);
    assert!(seen.iter().any(|e| matches!(e, LeaderEffect::NodeAck { node, version: 7, error: None } if node.id == "d1")), "{seen:?}");
    assert!(l.publishing(7).is_none(), "done with once every node is");
}

#[test]
fn a_full_queue_refuses_a_join_naming_the_bound() {
    let mut l = leader(Setup {
        limit: 2,
        ..Setup::default()
    });
    let validate = |l: &mut crate::leader_sim::L, id: &str, call: u32| {
        assert!(
            l.join_request(join_request(&peer(id, false)), call, 0)
                .is_ok()
        );
        let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
            panic!("validation first");
        };
        assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    };
    validate(&mut l, "d1", 1);
    // Its publication goes out and waits for d1's answer; its post-join
    // reroute holds one place.
    while l.poll().is_some() {}
    validate(&mut l, "d2", 2);
    validate(&mut l, "d3", 3);
    let seen = settle(&mut l, 0, &[]);
    let refused = answers(&seen);
    let [(3, Err(failure))] = refused.as_slice() else {
        panic!("{refused:?}");
    };
    assert!(failure.contains("holds at most [2] tasks"), "{failure}");
    assert!(failure.contains("{d3}"), "{failure}");
}

/// A leader whose state holds two Rust managers that never voted for it,
/// after a data node joined with each answer carrying `vote_of`.
fn with_silent_rust_voters(
    vote_of: impl Fn(
        &oss_transport::node::DiscoveryNode,
        i64,
    ) -> Option<oss_stock_coordination::wire::Join>,
) -> crate::leader_sim::L {
    let mut l = leader(Setup {
        nodes: vec![rust_peer("r2"), rust_peer("r3")],
        ..Setup::default()
    });
    assert!(
        l.join_request(join_request(&peer("d1", false)), 1, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let seen = crate::leader_sim::settle_with(&mut l, 0, &[], vote_of);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    l
}

#[test]
fn votes_that_come_with_acceptances_count_and_move_the_configuration() {
    let l = with_silent_rust_voters(|to, term| {
        let mut join = crate::leader_sim::vote(to);
        join.term = term;
        Some(join)
    });
    assert_eq!(l.state().version, 8, "the join, then the reconfiguration");
    assert_eq!(
        l.state()
            .metadata
            .coordination
            .last_accepted
            .as_slice()
            .len(),
        3
    );
}

#[test]
fn a_vote_of_another_term_with_an_acceptance_is_not_counted() {
    let l = with_silent_rust_voters(|to, _| Some(crate::leader_sim::vote_in(to, 1)));
    assert_eq!(l.state().version, 7);
    assert_eq!(
        l.state().metadata.coordination.last_accepted,
        config(&["rust"])
    );
    assert!(l.is_leading());
}

#[test]
fn a_joiners_vote_is_counted_from_its_request() {
    let mut l = leader(Setup::default());
    let r2 = rust_peer("r2");
    assert!(l.join_request(join_request(&r2), 1, 0).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    // Its acceptance carries no vote: the one it sent is kept.
    let seen = crate::leader_sim::settle_with(&mut l, 0, &[], |_, _| None);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert!(l.is_leading(), "{seen:?}");
}

#[test]
fn a_committed_round_waiting_for_its_apply_has_no_deadline() {
    let mut l = leader(Setup::default());
    assert!(
        l.join_request(join_request(&peer("d1", false)), 1, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("validation first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let mut applying = None;
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let join = crate::leader_sim::vote(to);
                l.publish_response(
                    to,
                    *version,
                    crate::leader_sim::accepted(TERM, *version, Some(join)),
                    0,
                );
            }
            LeaderEffect::Commit { to, version, .. } => l.commit_response(to, *version, Ok(()), 0),
            LeaderEffect::Apply { version, .. } => applying = Some(*version),
            _ => {}
        }
    }
    let version = applying.expect("to apply");
    assert_eq!(l.next_wake_ms(), None);
    l.wake(60_000);
    l.apply_failed(version + 1, "another version", 60_000);
    assert!(l.poll().is_none(), "nothing times out or fails");
    l.applied(version, 60_000);
    assert_eq!(answers(&settle(&mut l, 60_000, &[])), [(1, Ok(()))]);
}
