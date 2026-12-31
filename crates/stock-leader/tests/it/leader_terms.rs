use oss_stock_leader::LeaderEffect;
use oss_stock_manager::PreVoteRequest;
use oss_transport::stream::TaskId;

use crate::leader_edges::{stepped_down, validated};
use crate::leader_sim::{
    L, Setup, TERM, accepted, answers, join_request, leader, peer, rust, settle,
};

#[test]
fn a_join_of_a_later_term_comes_back_and_steps_the_leader_down() {
    let mut l = leader(Setup::default());
    let mut request = join_request(&peer("j1", true));
    request.minimum_term = TERM + 1;
    let Err((back, 9)) = l.join_request(request, 9, 0) else {
        panic!("handed back");
    };
    assert_eq!(back.minimum_term, TERM + 1);
    assert_eq!(
        stepped_down(&settle(&mut l, 0, &[])),
        Some("join request of a later term")
    );
}

/// Joins `d1`, every acceptance carrying no vote.
fn joined_without_votes(l: &mut L) -> Vec<LeaderEffect<u32>> {
    validated(l, "d1", 1);
    crate::leader_sim::settle_with(l, 0, &[], |_, _| None)
}

#[test]
fn a_manager_with_no_vote_kept_makes_the_leader_stand_again_after_the_round() {
    let mut l = leader(Setup {
        nodes: vec![crate::leader_sim::rust_peer("r2")],
        ..Setup::default()
    });
    let seen = joined_without_votes(&mut l);
    assert_eq!(answers(&seen), [(1, Ok(()))], "the state was applied");
    assert_eq!(stepped_down(&seen), Some("updateMaxTermSeen"));
    assert_eq!(l.max_term_seen(), TERM + 1);
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, LeaderEffect::Abdicated { .. }))
    );
}

#[test]
fn a_data_node_with_no_vote_moves_no_term() {
    let mut l = leader(Setup::default());
    let seen = joined_without_votes(&mut l);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert!(l.is_leading(), "{seen:?}");
    assert_eq!(l.max_term_seen(), TERM);
}

#[test]
fn a_late_answer_with_no_vote_stands_an_idle_leader_again() {
    let r2 = crate::leader_sim::rust_peer("r2");
    let mut l = leader(Setup {
        nodes: vec![r2.clone()],
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["r2"]);
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &["r2"]);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert!(l.is_leading());
    l.publish_response(&r2, 7, accepted(TERM, 7, None), 30_001);
    let seen = settle(&mut l, 30_001, &[]);
    assert_eq!(stepped_down(&seen), Some("updateMaxTermSeen"));
}

#[test]
fn a_late_vote_of_a_rust_manager_moves_the_configuration() {
    let r2 = crate::leader_sim::rust_peer("r2");
    let r3 = crate::leader_sim::rust_peer("r3");
    let mut l = leader(Setup {
        nodes: vec![r2.clone(), r3.clone()],
        voters: vec![r2.clone()],
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["r3"]);
    l.wake(30_000);
    let _ = settle(&mut l, 30_000, &["r3"]);
    assert_eq!(l.state().version, 7, "r3 had not voted: nothing to move");
    let late = crate::leader_sim::vote(&r3);
    l.publish_response(&r3, 7, accepted(TERM, 7, Some(late)), 30_001);
    let seen = settle(&mut l, 30_001, &[]);
    assert!(l.is_leading(), "{seen:?}");
    assert_eq!(l.state().version, 8, "the reconfiguration");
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
fn a_later_term_seen_mid_publication_waits_for_the_apply() {
    let mut l = leader(Setup {
        nodes: vec![peer("d0", false)],
        ..Setup::default()
    });
    validated(&mut l, "d1", 1);
    let _ = settle(&mut l, 0, &["d0"]);
    let later = PreVoteRequest {
        parent: TaskId::EMPTY,
        source: peer("j1", true),
        current_term: TERM + 1,
    };
    assert!(l.pre_vote_request(&later).is_err(), "still leading");
    assert!(l.is_leading());
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert_eq!(answers(&seen), [(1, Ok(()))]);
    assert_eq!(stepped_down(&seen), Some("updateMaxTermSeen"));
}

#[test]
fn pre_votes_are_refused_while_leading_and_a_later_term_stands_it_again() {
    let mut l = leader(Setup::default());
    let request = |term| PreVoteRequest {
        parent: TaskId::EMPTY,
        source: peer("j1", true),
        current_term: term,
    };
    let refused = l
        .pre_vote_request(&request(TERM))
        .expect_err("a leader refuses");
    assert!(
        refused.message.contains("there is already a leader"),
        "{}",
        refused.message
    );
    assert!(l.is_leading());
    let own = PreVoteRequest {
        source: rust(),
        ..request(TERM)
    };
    assert!(l.pre_vote_request(&own).is_ok(), "its own is answered");
    let answer = l
        .pre_vote_request(&request(TERM + 1))
        .expect("answered once down");
    assert_eq!(
        (
            answer.current_term,
            answer.last_accepted_term,
            answer.last_accepted_version
        ),
        (TERM, TERM, 6)
    );
    assert_eq!(
        stepped_down(&settle(&mut l, 0, &[])),
        Some("updateMaxTermSeen")
    );
}
