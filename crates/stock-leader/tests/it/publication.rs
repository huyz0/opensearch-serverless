use oss_stock_cluster_state::Set;
use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_leader::{Effect, Finished, Form, Publication, SendFailure, TargetState};
use oss_stock_manager::{CoordinationState, DefaultElectionStrategy, InMemoryPersistedState};

use crate::rounds::{
    TERM, VERSION, Voters, accepted, commit, finished, manager, node, sent, three, vote, with_nodes,
};

#[test]
fn managers_go_first_and_only_a_node_in_the_previous_state_gets_a_diff() {
    let local = manager("a");
    let data = node("d", "d-eph", false);
    let restarted = node("b", "b-new", true);
    let state = with_nodes(
        VERSION,
        &[data.clone(), local.clone(), restarted, manager("c")],
    );
    let previous = with_nodes(8, &[data, local.clone(), manager("b")]);
    let voters = Voters::new(&local, &["a", "b", "c"]);
    let mut publication = Publication::new(&state, &previous, &local, 0).unwrap();
    assert_eq!(
        sent(&publication.start(&[], &voters)),
        vec![
            ("a".to_owned(), Form::Diff),
            ("b".to_owned(), Form::Full),
            ("c".to_owned(), Form::Full),
            ("d".to_owned(), Form::Diff),
        ]
    );
    assert_eq!((publication.term(), publication.version()), (TERM, VERSION));

    let mut blocked = previous.clone();
    blocked.blocks.global = Set::from_vec(vec![ClusterBlock {
        id: 1,
        uuid: None,
        description: "state not recovered / initialized".to_owned(),
        retryable: true,
        disable_state_persistence: true,
        levels: Vec::new(),
        status: "SERVICE_UNAVAILABLE".to_owned(),
        allow_release_resources: false,
    }]);
    let mut publication = Publication::new(&state, &blocked, &local, 0).unwrap();
    assert!(
        sent(&publication.start(&[], &voters))
            .iter()
            .all(|(_, form)| *form == Form::Full)
    );
}

#[test]
fn a_quorum_commits_and_the_round_finishes_once_every_node_applied() {
    let (a, b, c, mut publication, mut voters) = three();
    assert_eq!(publication.start(&[], &voters).len(), 3);
    let a_vote = vote(&a, &a);
    assert!(
        publication
            .publish_response(&a, accepted(Some(a_vote.clone())), &mut voters, 1_010)
            .is_empty()
    );
    assert!(!publication.is_committed());
    let effects = publication.publish_response(&b, accepted(None), &mut voters, 1_025);
    assert_eq!(
        effects,
        vec![
            Effect::MissingJoin(b.clone()),
            Effect::Committed { elapsed_ms: 25 },
            Effect::Commit {
                to: a.clone(),
                commit: Box::new(commit(&a))
            },
            Effect::Commit {
                to: b.clone(),
                commit: Box::new(commit(&a))
            },
        ]
    );
    assert!(publication.is_committed());
    // A late acceptance gets the commit at once.
    let c_vote = vote(&c, &a);
    let effects =
        publication.publish_response(&c, accepted(Some(c_vote.clone())), &mut voters, 1_030);
    assert_eq!(
        effects,
        vec![Effect::Commit {
            to: c.clone(),
            commit: Box::new(commit(&a))
        }]
    );
    // An answer twice over is ignored.
    assert!(
        publication
            .publish_response(&c, accepted(None), &mut voters, 1_031)
            .is_empty()
    );

    assert!(publication.commit_response(&a, Ok(())).is_empty());
    assert_eq!(
        publication.commit_response(&b, Ok(())),
        vec![Effect::NodeAck {
            node: b.clone(),
            error: None
        }]
    );
    assert_eq!(
        publication.incomplete(),
        vec![(&c, TargetState::SentApplyCommit)]
    );
    let effects = publication.commit_response(&c, Ok(()));
    assert_eq!(
        effects.first(),
        Some(&Effect::NodeAck {
            node: c.clone(),
            error: None
        })
    );
    assert_eq!(
        finished(&effects),
        Some(&Finished {
            result: Ok(()),
            joins: vec![a_vote, c_vote],
        })
    );
    assert_eq!(publication.completed_nodes(), vec![a, b, c]);
    assert!(publication.is_completed());
    assert!(publication.incomplete().is_empty());
}

#[test]
fn a_round_whose_live_nodes_cannot_make_a_quorum_fails() {
    let (a, b, c, mut publication, voters) = three();
    publication.start(&[], &voters);
    let effects =
        publication.publish_failed(&b, SendFailure::Other("disconnected".into()), &voters);
    assert_eq!(
        effects,
        vec![Effect::NodeAck {
            node: b.clone(),
            error: Some("disconnected".into())
        }]
    );
    let effects = publication.faulty(&c, &voters);
    assert_eq!(
        effects.first(),
        Some(&Effect::NodeAck {
            node: c,
            error: Some("faulty node".into())
        })
    );
    let finished = finished(&effects).unwrap();
    assert_eq!(
        finished.result,
        Err("non-failed nodes do not form a quorum".to_owned())
    );
    assert!(publication.completed_nodes().is_empty());
    assert!(publication.is_completed());
    // Nothing after the end changes it.
    assert!(publication.faulty(&a, &voters).is_empty());
    assert!(publication.cancel("timed out").is_empty());
}

#[test]
fn faulty_nodes_given_at_the_start_are_never_sent_the_state() {
    let (_, b, c, mut publication, voters) = three();
    let effects = publication.start(std::slice::from_ref(&b), &voters);
    assert_eq!(
        effects.first(),
        Some(&Effect::NodeAck {
            node: b,
            error: Some("faulty node".into())
        })
    );
    assert_eq!(
        sent(&effects),
        vec![("a".to_owned(), Form::Diff), (c.id.clone(), Form::Diff)]
    );
}

#[test]
fn a_refused_diff_is_sent_again_whole_and_a_refused_whole_state_fails_the_node() {
    let (_, b, _, mut publication, voters) = three();
    publication.start(&[], &voters);
    let effects =
        publication.publish_failed(&b, SendFailure::Incompatible("no state".into()), &voters);
    assert_eq!(
        effects,
        vec![Effect::Publish {
            to: b.clone(),
            form: Form::Full
        }]
    );
    let effects =
        publication.publish_failed(&b, SendFailure::Incompatible("still".into()), &voters);
    assert_eq!(
        effects,
        vec![Effect::NodeAck {
            node: b,
            error: Some("still".into())
        }]
    );
}

#[test]
fn a_refused_acceptance_fails_that_node() {
    let (_, b, _, mut publication, mut voters) = three();
    publication.start(&[], &voters);
    voters.refuse = Some("b".to_owned());
    let effects = publication.publish_response(&b, accepted(None), &mut voters, 0);
    assert_eq!(
        effects,
        vec![
            Effect::MissingJoin(b.clone()),
            Effect::NodeAck {
                node: b.clone(),
                error: Some("refused b".into())
            },
        ]
    );
    assert!(!publication.is_completed());
}

#[test]
fn a_time_out_before_the_commit_fails_every_node_still_in_the_round() {
    let (a, b, c, mut publication, mut voters) = three();
    publication.start(&[], &voters);
    publication.publish_response(&a, accepted(Some(vote(&a, &a))), &mut voters, 0);
    let effects = publication.cancel("timed out after [30s]");
    let text = "publication cancelled before committing: timed out after [30s]".to_owned();
    let error = Some(text.clone());
    assert_eq!(
        effects.first(),
        Some(&Effect::NodeAck {
            node: b.clone(),
            error: error.clone()
        })
    );
    assert_eq!(
        effects.get(1),
        Some(&Effect::NodeAck {
            node: c,
            error: error.clone()
        })
    );
    // A failed round hands back no votes: the host is a candidate.
    assert_eq!(
        finished(&effects),
        Some(&Finished {
            result: Err(text),
            joins: Vec::new(),
        })
    );
    // A late answer to a failed node is ignored.
    assert!(
        publication
            .publish_response(&b, accepted(None), &mut voters, 0)
            .is_empty()
    );
    assert!(publication.commit_response(&b, Ok(())).is_empty());
}

#[test]
fn a_time_out_after_the_commit_ends_the_round_and_it_finishes_when_the_local_node_applies() {
    let (a, b, c, mut publication, mut voters) = three();
    publication.start(&[], &voters);
    publication.publish_response(&a, accepted(None), &mut voters, 0);
    publication.publish_response(&b, accepted(None), &mut voters, 0);
    assert!(publication.commit_response(&b, Ok(())).len() == 1);
    assert!(publication.cancel("timed out").is_empty());
    assert!(publication.is_completed());
    assert!(publication.cancel("again").is_empty());
    let effects = publication.commit_response(&a, Ok(()));
    assert_eq!(finished(&effects).unwrap().result, Ok(()));
    assert_eq!(publication.completed_nodes(), vec![a.clone(), b]);
    // A commit answer from a node that never accepted is ignored.
    assert!(publication.commit_response(&c, Ok(())).is_empty());
    // A late acceptance still gets the commit, and its vote goes to the host at once.
    let c_vote = vote(&c, &a);
    let effects = publication.publish_response(&c, accepted(Some(c_vote.clone())), &mut voters, 0);
    assert_eq!(
        effects,
        vec![
            Effect::Join(Box::new(c_vote)),
            Effect::Commit {
                to: c.clone(),
                commit: Box::new(commit(&a))
            },
        ]
    );
    assert_eq!(
        publication.commit_response(&c, Ok(())),
        vec![Effect::NodeAck {
            node: c,
            error: None
        }]
    );
    assert!(publication.incomplete().is_empty());
}

#[test]
fn a_local_node_that_fails_to_apply_fails_the_round() {
    let (a, b, c, mut publication, mut voters) = three();
    publication.start(&[], &voters);
    for node in [&a, &b, &c] {
        publication.publish_response(node, accepted(None), &mut voters, 0);
    }
    publication.commit_response(&b, Ok(()));
    publication.commit_response(&c, Err("apply failed".into()));
    let effects = publication.commit_response(&a, Err("local apply failed".into()));
    assert_eq!(
        finished(&effects).unwrap().result,
        Err("local apply failed".to_owned())
    );
}

#[test]
fn a_vote_after_a_failed_round_is_dropped() {
    let (a, b, c, mut publication, mut voters) = three();
    publication.start(&[], &voters);
    publication.publish_response(&a, accepted(None), &mut voters, 0);
    publication.publish_response(&b, accepted(Some(vote(&b, &a))), &mut voters, 0);
    publication.cancel("timed out");
    let effects = publication.commit_response(&a, Err("local apply failed".into()));
    assert_eq!(
        finished(&effects),
        Some(&Finished {
            result: Err("local apply failed".to_owned()),
            joins: Vec::new(),
        })
    );
    let effects = publication.publish_response(&c, accepted(Some(vote(&c, &a))), &mut voters, 0);
    assert_eq!(
        effects,
        vec![Effect::Commit {
            to: c,
            commit: Box::new(commit(&a))
        }]
    );
}

#[test]
fn the_local_node_must_be_in_the_published_state() {
    let state = with_nodes(VERSION, &[manager("b")]);
    let error = Publication::new(&state, &state, &manager("a"), 0)
        .err()
        .unwrap();
    assert_eq!(error, "the local node [a] is not in the published state");
}

#[test]
fn the_coordination_state_decides_acceptances_and_quorums() {
    let (a, b, c) = (manager("a"), manager("b"), manager("c"));
    let mut published = with_nodes(VERSION, &[a.clone(), b.clone(), c.clone()]);
    let config = Set::from_vec(vec!["a".into(), "b".into(), "c".into()]);
    published.metadata.coordination.last_accepted = config.clone();
    published.metadata.coordination.last_committed = config;
    let persisted = InMemoryPersistedState::new(TERM, published.clone());
    let mut coordination = CoordinationState::new(a.clone(), persisted, DefaultElectionStrategy);
    let mut publication = Publication::new(&published, &published, &a, 0).unwrap();
    assert_eq!(publication.start(&[], &coordination).len(), 3);
    // Not elected: each acceptance is refused, and two refusals end the round.
    let effects = publication.publish_response(&b, accepted(None), &mut coordination, 0);
    assert_eq!(
        effects.get(1),
        Some(&Effect::NodeAck {
            node: b,
            error: Some("election not won".into())
        })
    );
    let effects = publication.publish_response(&c, accepted(None), &mut coordination, 0);
    assert_eq!(
        finished(&effects).unwrap().result,
        Err("non-failed nodes do not form a quorum".to_owned())
    );
}

#[test]
fn target_states_carry_the_java_names() {
    let names: Vec<_> = [
        TargetState::NotStarted,
        TargetState::Failed,
        TargetState::SentPublishRequest,
        TargetState::WaitingForQuorum,
        TargetState::SentApplyCommit,
        TargetState::AppliedCommit,
    ]
    .into_iter()
    .map(TargetState::name)
    .collect();
    assert_eq!(
        names,
        [
            "NOT_STARTED",
            "FAILED",
            "SENT_PUBLISH_REQUEST",
            "WAITING_FOR_QUORUM",
            "SENT_APPLY_COMMIT",
            "APPLIED_COMMIT"
        ]
    );
}
