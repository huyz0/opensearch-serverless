use std::net::{IpAddr, Ipv4Addr};

use oss_stock_cluster_state::Set;
use oss_stock_coordination::actions::{
    COMMIT_STATE, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::wire::{
    Join, JoinRequest, MAX_MESSAGE_BYTES, PreVoteResponse, PublishResponse,
    PublishWithJoinResponse, RejectionKind, encode,
};
use oss_stock_coordination::{CallFailure, Follower, Millis, RequestId};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

use super::super::tests::{Scratch, member};
use super::{CALLS, Out, Stand};
use crate::profile::stock::applier::StateApplier;

const TERM: i64 = 3;
const VERSION: i64 = 5;

fn java(id: &str, port: i32) -> DiscoveryNode {
    DiscoveryNode {
        name: id.into(),
        id: id.into(),
        ephemeral_id: format!("{id}-eph"),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: vec![
            NodeRole::new("cluster_manager", "m", false),
            NodeRole::data(),
        ],
        version: WireVersion::SHELL,
    }
}

/// An eligible member that voted with `j1` and `j2` in a committed
/// state, and that found `j1`.
struct Rig {
    _dir: Scratch,
    follower: Follower<StateApplier>,
    stand: Stand,
    j1: DiscoveryNode,
    now: Millis,
}

impl Rig {
    fn new(tag: &str) -> Self {
        let dir = Scratch::new(tag);
        let config = member(&dir);
        let local = config.local(config.bind);
        let j1 = java("j1", 19301);
        {
            let mut voter = config
                .manager
                .clone()
                .unwrap()
                .open("prod", || unreachable!())
                .unwrap();
            voter.store_term(TERM).unwrap();
            let mut state = oss_stock_manager::disk::empty_state("prod");
            state.version = VERSION;
            state.metadata.coordination.term = TERM;
            state.metadata.cluster_uuid = "c-1".into();
            state.metadata.cluster_uuid_committed = true;
            let voters = Set::from_vec(vec![config.id.clone(), "j1".into(), "j2".into()]);
            state.metadata.coordination.last_committed = voters.clone();
            state.metadata.coordination.last_accepted = voters;
            voter.store_state(&state).unwrap();
            voter.store_commit().unwrap();
        }
        let mut follower =
            super::super::follower(&config, local.clone(), vec![j1.address.clone()]).unwrap();
        follower.start(0);
        while follower.poll().is_some() {}
        follower.connected(0, &j1.address, j1.clone());
        while follower.poll().is_some() {}
        let stand = Stand::new(local, Box::new(|| 0));
        Self {
            _dir: dir,
            follower,
            stand,
            j1,
            now: 0,
        }
    }

    /// Runs the timer until it fires once.
    fn fire(&mut self) {
        self.stand.tick(&mut self.follower, self.now);
        let due = self.stand.next_wake().expect("the timer is armed");
        self.now = due;
        self.stand.tick(&mut self.follower, self.now);
    }

    fn outs(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.stand.poll()).collect()
    }

    fn answer(&mut self, call: oss_stock_coordination::CallId, body: Vec<u8>) {
        self.stand
            .answered(&mut self.follower, self.now, call, Ok(&body));
    }

    fn ask(&mut self, id: u64, action: &str, body: &[u8]) -> bool {
        self.stand
            .request(&mut self.follower, self.now, (RequestId(id), action), body)
    }
}

fn sent(outs: &[Out], wanted: &str) -> Vec<oss_stock_coordination::CallId> {
    outs.iter()
        .filter_map(|out| match out {
            Out::Send { call, action, .. } if *action == wanted => Some(*call),
            _ => None,
        })
        .collect()
}

fn pre_vote(term: i64) -> Vec<u8> {
    encode(MAX_MESSAGE_BYTES, |o| {
        PreVoteResponse {
            current_term: term,
            last_accepted_term: TERM,
            last_accepted_version: VERSION,
        }
        .write(o)
    })
    .unwrap()
}

fn join_body(source: &DiscoveryNode, target: &DiscoveryNode, term: i64) -> Vec<u8> {
    let request = JoinRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        minimum_term: term,
        join: Some(Join {
            source: source.clone(),
            target: target.clone(),
            term,
            last_accepted_term: TERM,
            last_accepted_version: VERSION,
        }),
    };
    encode(MAX_MESSAGE_BYTES, |o| request.write(o)).unwrap()
}

#[test]
fn the_timer_waits_for_a_candidate() {
    let mut rig = Rig::new("stand-timer");
    assert_eq!(rig.stand.next_wake(), None, "nothing armed before a tick");
    rig.stand.tick(&mut rig.follower, 0);
    assert!(rig.stand.next_wake().is_some(), "a candidate arms it");
    assert!(!rig.stand.holds());
}

#[test]
fn a_member_stands_wins_publishes_and_hands_the_role_on() {
    let mut rig = Rig::new("stand-win");
    rig.fire();
    assert!(rig.stand.holds(), "the caretaker holds the term");
    assert!(rig.follower.suspended());
    assert!(!rig.follower.applier().votes(), "the voter is lent");
    let outs = rig.outs();
    let pre_votes = sent(&outs, REQUEST_PRE_VOTE);
    assert_eq!(pre_votes.len(), 1);
    assert_ne!(pre_votes[0].0 & CALLS, 0, "its calls carry the bit");

    rig.answer(pre_votes[0], pre_vote(TERM));
    let outs = rig.outs();
    assert_eq!(sent(&outs, START_JOIN).len(), 1, "j1 is asked to vote");

    let local = rig.follower.local().clone();
    let j1 = rig.j1.clone();
    assert!(rig.ask(1, JOIN, &join_body(&j1, &local, TERM + 1)));
    let outs = rig.outs();
    assert!(matches!(
        outs.first(),
        Some(Out::Reply {
            request: RequestId(1),
            result: Ok(_)
        })
    ));
    let publishes = sent(&outs, PUBLISH_STATE);
    assert_eq!(publishes.len(), 1, "won: the state goes to j1");
    assert!(
        rig.ask(2, LEADER_CHECK, &[]),
        "a leader answers leader checks"
    );
    assert!(matches!(
        rig.outs().first(),
        Some(Out::Reply {
            request: RequestId(2),
            result: Ok(_)
        })
    ));

    let accepted = encode(MAX_MESSAGE_BYTES, |o| {
        PublishWithJoinResponse {
            publish: PublishResponse {
                term: TERM + 1,
                version: VERSION + 1,
            },
            join: None,
        }
        .write(o)
    })
    .unwrap();
    rig.answer(publishes[0], accepted);
    let outs = rig.outs();
    assert_eq!(sent(&outs, COMMIT_STATE).len(), 1);
    let applied = outs.iter().find_map(|out| match out {
        Out::Apply(state) => Some(state.version),
        _ => None,
    });
    assert_eq!(
        applied,
        Some(VERSION + 1),
        "the committed state applies here"
    );
    let hand_over = sent(&outs, START_JOIN);
    assert_eq!(hand_over.len(), 1, "j1 is handed the role");

    assert!(!rig.stand.holds(), "the term is back with the follower");
    assert!(!rig.follower.suspended());
    assert!(rig.follower.applier().votes());
    assert_eq!(rig.follower.current_term(), TERM + 2, "its own vote for j1");
    assert_eq!(rig.follower.accepted().version, VERSION + 1);
    let times = oss_stock_manager::election::ElectionTimes::default();
    assert_eq!(
        rig.stand.next_wake(),
        Some(rig.now + super::millis(times.max + times.duration)),
        "the Java target gets the longest election delay to win"
    );
}

#[test]
fn a_round_that_does_not_win_gives_the_term_back_at_the_next_firing() {
    let mut rig = Rig::new("stand-lose");
    rig.fire();
    assert!(rig.stand.holds());
    let refused = sent(&rig.outs(), REQUEST_PRE_VOTE)[0];
    rig.stand.answered(
        &mut rig.follower,
        rig.now,
        refused,
        Err(CallFailure::Disconnected),
    );
    rig.fire();
    assert!(!rig.stand.holds(), "the follower may find a manager now");
    assert!(!rig.follower.suspended());
    assert_eq!(rig.follower.current_term(), TERM);
    rig.fire();
    assert!(rig.stand.holds(), "and the next firing stands again");
}

#[test]
fn requests_that_move_the_term_go_back_to_the_follower() {
    let mut rig = Rig::new("stand-route");
    rig.fire();
    assert!(rig.stand.holds());
    assert!(
        !rig.ask(1, LEADER_CHECK, &[]),
        "a candidate leaves leader checks to the follower"
    );
    assert!(rig.stand.holds());
    assert!(!rig.ask(2, PUBLISH_STATE, &[]));
    assert!(
        !rig.stand.holds(),
        "a publication from a manager ends standing"
    );
    assert!(rig.follower.applier().votes());
    assert!(
        !rig.ask(3, REQUEST_PRE_VOTE, &[]),
        "the follower answers now"
    );
}

#[test]
fn a_join_without_a_vote_or_unreadable_is_refused() {
    let mut rig = Rig::new("stand-join");
    rig.fire();
    rig.outs();
    let request = JoinRequest {
        parent: TaskId::EMPTY,
        source: rig.j1.clone(),
        minimum_term: TERM,
        join: None,
    };
    let body = encode(MAX_MESSAGE_BYTES, |o| request.write(o)).unwrap();
    assert!(rig.ask(1, JOIN, &body));
    assert!(rig.ask(2, JOIN, b"\x01"));
    assert!(rig.ask(3, REQUEST_PRE_VOTE, b"\x01"));
    let outs = rig.outs();
    let refusals: Vec<_> = outs
        .iter()
        .filter_map(|out| match out {
            Out::Reply {
                result: Err(rejection),
                ..
            } => Some((rejection.kind, rejection.message.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(refusals.len(), 3);
    assert_eq!(
        refusals[0].1,
        "this node stands for election and takes no joiner without a vote"
    );
    assert!(refusals[1].1.starts_with("failed to read the request: "));
    assert_eq!(refusals[2].0, RejectionKind::IllegalState);
    assert!(rig.stand.holds());
}

#[test]
fn a_pre_vote_while_standing_is_answered_by_the_caretaker() {
    let mut rig = Rig::new("stand-prevote");
    rig.fire();
    rig.outs();
    let asked = oss_stock_coordination::wire::PreVoteRequest {
        parent: TaskId::EMPTY,
        source: rig.j1.clone(),
        current_term: TERM,
    };
    let body = encode(MAX_MESSAGE_BYTES, |o| asked.write(o)).unwrap();
    assert!(rig.ask(1, REQUEST_PRE_VOTE, &body));
    let outs = rig.outs();
    let Some(Out::Reply {
        result: Ok(bytes), ..
    }) = outs.first()
    else {
        panic!("an answer: {outs:?}");
    };
    let answer =
        oss_stock_coordination::wire::decode(bytes, "a pre-vote answer", PreVoteResponse::read)
            .unwrap();
    assert_eq!(answer.current_term, TERM);
    assert_eq!(answer.last_accepted_version, VERSION);
}

#[test]
fn a_publication_past_its_timeout_fails() {
    let mut rig = Rig::new("stand-timeout");
    rig.fire();
    let pre = sent(&rig.outs(), REQUEST_PRE_VOTE)[0];
    rig.answer(pre, pre_vote(TERM));
    rig.outs();
    let local = rig.follower.local().clone();
    let j1 = rig.j1.clone();
    rig.ask(1, JOIN, &join_body(&j1, &local, TERM + 1));
    rig.outs();
    let deadline = rig.stand.next_wake().expect("the publish timeout");
    assert_eq!(deadline, rig.now + super::PUBLISH_TIMEOUT);
    rig.now = deadline;
    rig.stand.tick(&mut rig.follower, rig.now);
    assert!(rig.stand.holds(), "a failed publication keeps the term");
    assert_eq!(sent(&rig.outs(), COMMIT_STATE).len(), 0);
}

#[test]
fn a_failed_write_while_standing_halts_the_member() {
    let mut rig = Rig::new("stand-halt");
    rig.fire();
    let pre = sent(&rig.outs(), REQUEST_PRE_VOTE)[0];
    // The directory goes: the start-join's term cannot be written.
    let dir = rig._dir.0.clone();
    std::fs::remove_file(dir.join("manifest.st")).unwrap();
    std::fs::create_dir(dir.join("manifest.st")).unwrap();
    std::fs::write(dir.join("manifest.st").join("x"), b"x").unwrap();
    rig.answer(pre, pre_vote(TERM));
    assert!(!rig.stand.holds());
    assert!(rig.follower.halted().is_some(), "the follower halted");
    assert!(sent(&rig.outs(), START_JOIN).is_empty(), "no vote leaves");
    rig.stand.tick(&mut rig.follower, rig.now + 60_000);
    assert_eq!(
        rig.stand.next_wake(),
        None,
        "a halted member stands no more"
    );
}
