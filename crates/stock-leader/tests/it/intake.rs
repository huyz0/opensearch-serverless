use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::customs::routing::Decommission;
use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{Join, JoinRequest};
use oss_stock_leader::{
    ELECT_LEADER, JOIN_EXISTING_LEADER, JoinIntake, JoinRefusal, JoinStep, JoinTask, Role, Votes,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

use crate::rounds::{manager, node, with_nodes};

/// Records what the intake asks of the coordination; refuses votes in
/// `refuse_term`; a vote above `term` makes it stand again; the
/// `wins_at`-th vote wins its election.
struct Coord {
    terms: Vec<i64>,
    votes: Vec<String>,
    refuse_term: Option<i64>,
    term: i64,
    role: Role,
    wins_at: usize,
}

impl Coord {
    fn new(role: Role) -> Self {
        Self {
            terms: Vec::new(),
            votes: Vec::new(),
            refuse_term: None,
            term: 4,
            role,
            wins_at: usize::MAX,
        }
    }
}

impl Default for Coord {
    fn default() -> Self {
        Self::new(Role::Candidate)
    }
}

impl Votes for Coord {
    fn term_seen(&mut self, term: i64) {
        self.terms.push(term);
    }

    fn vote(&mut self, join: &Join) -> Result<(), JoinRefusal> {
        if join.term > self.term {
            self.term = join.term;
            self.role = Role::Candidate;
        }
        if self.refuse_term == Some(join.term) {
            return Err(JoinRefusal {
                exception: "CoordinationStateRejectedException",
                message: format!("incoming term {} does not match", join.term),
            });
        }
        self.votes.push(join.source.id.clone());
        Ok(())
    }

    fn role(&self) -> Role {
        self.role
    }

    fn election_won(&self) -> bool {
        self.votes.len() >= self.wins_at
    }
}

fn request(source: &DiscoveryNode, vote_term: Option<i64>) -> JoinRequest {
    JoinRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        minimum_term: 3,
        join: vote_term.map(|term| Join {
            source: source.clone(),
            target: manager("a"),
            term,
            last_accepted_term: 1,
            last_accepted_version: 9,
        }),
    }
}

fn led() -> ClusterState {
    let mut state = with_nodes(9, &[manager("a")]);
    state.nodes.cluster_manager = Some("a".to_owned());
    state
}

fn unled() -> ClusterState {
    with_nodes(9, &[manager("a")])
}

fn refusal<C: std::fmt::Debug>(steps: &[JoinStep<C>]) -> (&str, &str) {
    match steps {
        [JoinStep::Refuse { refusal, .. }] => (refusal.exception, refusal.message.as_str()),
        other => panic!("not one refusal: {other:?}"),
    }
}

fn task(node: &DiscoveryNode, reason: &str) -> Box<JoinTask> {
    Box::new(JoinTask {
        node: node.clone(),
        reason: reason.to_owned(),
    })
}

#[test]
fn the_elected_manager_has_the_joiner_validate_then_submits_its_task() {
    let mut intake = JoinIntake::new(8);
    intake.became_leader();
    let mut coord = Coord::new(Role::Leader);
    let b = manager("b");
    let steps = intake.receive(request(&b, Some(4)), 1, &led(), "a", &mut coord);
    let [
        JoinStep::Validate {
            call: 1,
            request: sent,
        },
    ] = steps.as_slice()
    else {
        panic!("{steps:?}");
    };
    // Nothing counted before the joiner validated.
    assert!(coord.terms.is_empty() && coord.votes.is_empty());
    let steps = intake.validated(sent.clone(), 1, Ok(()), &mut coord);
    assert_eq!(
        steps,
        vec![JoinStep::Submit {
            call: 1,
            task: task(&b, JOIN_EXISTING_LEADER)
        }]
    );
    // The request's term is the larger of its minimum and its vote's.
    assert_eq!(coord.terms, vec![4]);
    assert_eq!(coord.votes, vec!["b".to_owned()]);
}

#[test]
fn a_failed_validation_refuses_the_join() {
    let mut intake = JoinIntake::new(8);
    intake.became_leader();
    let mut coord = Coord::new(Role::Leader);
    let b = manager("b");
    let sent = Box::new(request(&b, None));
    let steps = intake.validated(
        sent,
        2,
        Err("different cluster uuid".to_owned()),
        &mut coord,
    );
    assert_eq!(
        refusal(&steps),
        (
            "IllegalStateException",
            "failure when sending a validation request to node: different cluster uuid"
        )
    );
    assert!(coord.terms.is_empty());
}

#[test]
fn the_elected_manager_runs_the_built_in_validators_before_validation() {
    let mut intake = JoinIntake::new(8);
    intake.became_leader();
    let mut coord = Coord::new(Role::Leader);
    let mut old = node("o", "o-eph", false);
    old.version = WireVersion::from_id(2_190_099);
    // Recovered or not, the validators run.
    let mut unrecovered = led();
    unrecovered.blocks.global = Set::from_vec(vec![unrecovered_block()]);
    for (call, state) in [(1, led()), (2, unrecovered.clone())] {
        let steps = intake.receive(request(&old, None), call, &state, "a", &mut coord);
        let message = refusal(&steps).1;
        assert!(message.ends_with("which is incompatible."), "{message}");
    }
    let steps = intake.receive(
        request(&manager("b"), None),
        3,
        &unrecovered,
        "a",
        &mut coord,
    );
    assert!(matches!(
        steps.as_slice(),
        [JoinStep::Validate { call: 3, .. }]
    ));

    let mut zoned = node("z", "z-eph", false);
    zoned.attributes.push(("zone".to_owned(), "z1".to_owned()));
    let mut state = led();
    state.metadata.customs.insert(
        "decommissionedAttribute".to_owned(),
        Box::new(Decommission {
            attribute: "zone".to_owned(),
            value: "z1".to_owned(),
            status: "in_progress".to_owned(),
            request_id: "r".to_owned(),
        }),
    );
    let steps = intake.receive(request(&zoned, None), 4, &state, "a", &mut coord);
    assert_eq!(refusal(&steps).0, "NodeDecommissionedException");
    assert!(coord.terms.is_empty());
}

fn unrecovered_block() -> ClusterBlock {
    ClusterBlock {
        id: 1,
        uuid: None,
        description: "state not recovered / initialized".to_owned(),
        retryable: true,
        disable_state_persistence: true,
        levels: Vec::new(),
        status: "SERVICE_UNAVAILABLE".to_owned(),
        allow_release_resources: false,
    }
}

#[test]
fn a_refused_vote_refuses_the_join() {
    let mut intake = JoinIntake::new(8);
    let mut coord = Coord {
        refuse_term: Some(5),
        ..Coord::default()
    };
    let b = manager("b");
    let steps = intake.receive(request(&b, Some(5)), 1, &unled(), "a", &mut coord);
    assert_eq!(
        refusal(&steps),
        (
            "CoordinationStateRejectedException",
            "incoming term 5 does not match"
        )
    );
    assert_eq!(coord.terms, vec![5]);
    assert_eq!(intake.held(), 0);
}

#[test]
fn a_candidate_holds_the_latest_request_of_each_node_until_it_wins() {
    let mut intake = JoinIntake::new(8);
    let mut coord = Coord::default();
    let (b, c) = (manager("b"), node("c", "c-eph", false));
    // Not elected in the manager's state: processed at once, no validation.
    let steps = intake.receive(request(&b, Some(4)), 1, &unled(), "a", &mut coord);
    assert_eq!(steps, vec![JoinStep::Held]);
    assert_eq!(coord.votes, vec!["b".to_owned()]);
    intake.receive(request(&c, None), 2, &unled(), "a", &mut coord);
    let steps = intake.receive(request(&b, Some(4)), 3, &unled(), "a", &mut coord);
    let (exception, message) = refusal(&steps);
    assert_eq!(exception, "CoordinationStateRejectedException");
    assert!(
        message.starts_with("received a newer join from {b}{b}{b-eph}"),
        "{message}"
    );
    assert_eq!(intake.held(), 2);
    assert_eq!(
        intake.became_leader(),
        vec![(2, *task(&c, ELECT_LEADER)), (3, *task(&b, ELECT_LEADER))]
    );
    assert_eq!(intake.held(), 0);
    // Elected already: nothing more comes out.
    assert!(intake.became_leader().is_empty());
}

#[test]
fn a_candidate_that_follows_refuses_what_it_held_and_later_requests() {
    let mut intake = JoinIntake::new(8);
    let mut coord = Coord::default();
    intake.receive(request(&manager("b"), None), 1, &unled(), "a", &mut coord);
    let steps = intake.became_follower();
    coord.role = Role::Follower;
    assert_eq!(
        refusal(&steps),
        ("CoordinationStateRejectedException", "became follower")
    );
    let steps = intake.receive(request(&manager("c"), None), 2, &unled(), "a", &mut coord);
    assert_eq!(
        refusal(&steps),
        (
            "CoordinationStateRejectedException",
            "join target is a follower"
        )
    );
    // Standing again, it holds.
    intake.became_candidate();
    coord.role = Role::Candidate;
    let steps = intake.receive(request(&manager("c"), None), 3, &unled(), "a", &mut coord);
    assert_eq!(steps, vec![JoinStep::Held]);
    assert!(intake.became_leader().len() == 1);
}

#[test]
fn a_candidate_holds_at_most_its_bound() {
    let mut intake = JoinIntake::new(1);
    let mut coord = Coord::default();
    intake.receive(request(&manager("b"), None), 1, &unled(), "a", &mut coord);
    let steps = intake.receive(
        request(&manager("c"), Some(4)),
        2,
        &unled(),
        "a",
        &mut coord,
    );
    // Refused before its vote is counted.
    assert!(coord.votes.is_empty());
    let message = refusal(&steps).1;
    assert!(
        message.starts_with("a candidate holds at most [1] join requests"),
        "{message}"
    );
    // A newer request from a node it holds still replaces the older one.
    let steps = intake.receive(request(&manager("b"), None), 3, &unled(), "a", &mut coord);
    assert!(matches!(
        steps.as_slice(),
        [JoinStep::Refuse { call: 1, .. }]
    ));
    assert_eq!(intake.held(), 1);
}

#[test]
fn a_vote_that_wins_is_held_then_elects_with_the_batch() {
    let mut intake = JoinIntake::new(8);
    let mut coord = Coord {
        wins_at: 2,
        ..Coord::default()
    };
    let (b, c) = (manager("b"), manager("c"));
    // The minimum term wins over a lower vote's.
    let mut low = request(&b, Some(2));
    low.minimum_term = 6;
    assert_eq!(
        intake.receive(low, 1, &unled(), "a", &mut coord),
        vec![JoinStep::Held]
    );
    assert_eq!(coord.terms, vec![6]);
    let steps = intake.receive(request(&c, Some(4)), 2, &unled(), "a", &mut coord);
    assert_eq!(steps, vec![JoinStep::Held, JoinStep::Won]);
    let tasks = intake.became_leader();
    assert_eq!(
        tasks.iter().map(|(call, _)| *call).collect::<Vec<_>>(),
        vec![1, 2]
    );
    // Won already: a later vote does not win again.
    let steps = intake.receive(
        request(&manager("d"), Some(4)),
        3,
        &unled(),
        "a",
        &mut coord,
    );
    assert!(!steps.contains(&JoinStep::Won));
}

#[test]
fn a_higher_term_vote_makes_a_leader_or_follower_hold_the_request() {
    for role in [Role::Leader, Role::Follower] {
        let mut intake = JoinIntake::new(8);
        if role == Role::Leader {
            intake.became_leader();
        } else {
            intake.became_follower();
        }
        let mut coord = Coord::new(role);
        let steps = intake.receive(
            request(&manager("b"), Some(9)),
            1,
            &unled(),
            "a",
            &mut coord,
        );
        assert_eq!(steps, vec![JoinStep::Held], "{role:?}");
        assert_eq!(intake.held(), 1);
    }
    // A refused higher-term vote still makes it stand.
    let mut intake = JoinIntake::new(8);
    intake.became_follower();
    let mut coord = Coord::new(Role::Follower);
    coord.refuse_term = Some(9);
    intake.receive(
        request(&manager("b"), Some(9)),
        1,
        &unled(),
        "a",
        &mut coord,
    );
    let steps = intake.receive(request(&manager("c"), None), 2, &unled(), "a", &mut coord);
    assert_eq!(steps, vec![JoinStep::Held]);
}

#[test]
fn a_request_validated_after_the_role_changed_goes_to_the_new_one() {
    let mut intake = JoinIntake::new(8);
    intake.became_leader();
    let mut coord = Coord::new(Role::Leader);
    let steps = intake.receive(request(&manager("b"), None), 1, &led(), "a", &mut coord);
    let [JoinStep::Validate { request: sent, .. }] = steps.as_slice() else {
        panic!("{steps:?}");
    };
    intake.became_candidate();
    coord.role = Role::Candidate;
    assert_eq!(
        intake.validated(sent.clone(), 1, Ok(()), &mut coord),
        vec![JoinStep::Held]
    );
}
