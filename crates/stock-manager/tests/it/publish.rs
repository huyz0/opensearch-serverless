//! `CoordinationStateTests` at 3.10.0 for publication: publish requests,
//! publish responses and commits.

use oss_stock_coordination::wire::PublishResponse;

use crate::state::{bootstrapped, elected, message, reconfiguring};
use crate::support::{config, state, value};

#[test]
fn publish_requests() {
    let initial = config(&["node1"]);
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    t.cs1.handle_start_join(&n1, 4).unwrap();
    let response = t
        .cs1
        .handle_publish_request(state(4, 5, &n1, &initial, &initial, 13))
        .unwrap();
    assert_eq!(
        response,
        PublishResponse {
            term: 4,
            version: 5
        }
    );
    assert_eq!(value(t.cs1.last_accepted()), 13);
    t.cs1
        .handle_publish_request(state(4, 6, &n1, &initial, &initial, 13))
        .unwrap();
    for (term, version, words) in [
        (5, 7, "does not match current term"),
        (3, 7, "does not match current term"),
        (4, 6, "lower or equal to current version"),
        (4, 1, "lower or equal to current version"),
    ] {
        let refused = t
            .cs1
            .handle_publish_request(state(term, version, &n1, &initial, &initial, 13))
            .unwrap_err();
        assert!(message(refused).contains(words), "{term} {version}");
    }
    // A fresh manager's first state, of a term above the last accepted one.
    let n2 = t.n2.clone();
    t.cs2.handle_start_join(&n1, 4).unwrap();
    t.cs2
        .handle_publish_request(state(4, 8, &n2, &initial, &initial, 42))
        .unwrap();
    assert_eq!(t.cs2.last_accepted_term(), 4);
}

#[test]
fn publish_responses_commit_on_a_quorum() {
    let (mut t, _) = elected();
    let n1 = t.n1.clone();
    let initial = config(&["node1"]);
    let s = state(3, 2, &n1, &initial, &initial, 42);
    t.cs1.handle_client_value(&s).unwrap();
    let response = t.cs1.handle_publish_request(s).unwrap();
    // A vote from outside the configurations commits nothing.
    let n2 = t.n2.clone();
    assert_eq!(t.cs1.handle_publish_response(&n2, response).unwrap(), None);
    let commit = t
        .cs1
        .handle_publish_response(&n1, response)
        .unwrap()
        .expect("a quorum commits");
    assert_eq!(
        (commit.term, commit.version, commit.source.id.as_str()),
        (3, 2, "node1")
    );
    t.cs1.handle_commit(commit.term, commit.version).unwrap();
    assert!(t.cs1.last_accepted().metadata.cluster_uuid_committed);
    assert!(t.cs1.invariant_holds());
}

#[test]
fn publish_response_refusals() {
    let initial = config(&["node1"]);
    let (mut t, _) = elected();
    let n1 = t.n1.clone();
    let s = state(3, 2, &n1, &initial, &initial, 42);
    t.cs1.handle_client_value(&s).unwrap();
    t.cs1.handle_publish_request(s).unwrap();
    for (term, version, words) in [
        (2, 2, "does not match current term"),
        (3, 1, "incoming version 1 does not match current version 2"),
    ] {
        let refused = t
            .cs1
            .handle_publish_response(&n1, PublishResponse { term, version })
            .unwrap_err();
        assert!(message(refused).contains(words));
    }
    // Stood down: a start join of another node's term resets the election.
    let n2 = t.n2.clone();
    t.cs1.handle_start_join(&n2, 4).unwrap();
    let refused = t
        .cs1
        .handle_publish_response(
            &n1,
            PublishResponse {
                term: 3,
                version: 2,
            },
        )
        .unwrap_err();
    assert!(message(refused).contains("election not won"));
}

#[test]
fn a_reconfiguration_commits_only_with_both_quorums() {
    let mut t = reconfiguring();
    let (n1, n2) = (t.n1.clone(), t.n2.clone());
    let response = PublishResponse {
        term: 3,
        version: 2,
    };
    // node1 alone is a quorum of the committed {node1}, not of the published {node2}.
    assert_eq!(t.cs1.handle_publish_response(&n1, response).unwrap(), None);
    let commit = t.cs1.handle_publish_response(&n2, response).unwrap();
    assert!(commit.is_some());
    t.cs1.handle_commit(3, 2).unwrap();
    assert_eq!(t.cs1.last_committed_configuration(), &config(&["node2"]));
}

#[test]
fn commit_refusals() {
    let initial = config(&["node1"]);
    let (mut t, _) = elected();
    let n1 = t.n1.clone();
    let s = state(3, 2, &n1, &initial, &initial, 7);
    t.cs1.handle_client_value(&s).unwrap();
    t.cs1.handle_publish_request(s).unwrap();
    for (term, version, words) in [
        (2, 2, "does not match current term"),
        (3, 5, "does not match current version"),
    ] {
        let refused = t.cs1.handle_commit(term, version).unwrap_err();
        assert!(message(refused).contains(words));
    }
    // Moved to a newer term than the last accepted one.
    t.cs1.handle_start_join(&n1, 4).unwrap();
    let refused = t.cs1.handle_commit(4, 2).unwrap_err();
    assert_eq!(
        message(refused),
        "incoming term 4 does not match last accepted term 3"
    );
}
