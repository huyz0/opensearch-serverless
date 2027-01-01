use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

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
        Self::with_voters(tag, &["j1", "j2"])
    }

    /// As [`Rig::new`], with `others` the other voters.
    fn with_voters(tag: &str, others: &[&str]) -> Self {
        Self::with_state(tag, others, |_| {})
    }

    /// As [`Rig::with_voters`], its committed state changed by `change`.
    fn with_state(
        tag: &str,
        others: &[&str],
        change: impl FnOnce(&mut oss_stock_cluster_state::ClusterState),
    ) -> Self {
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
            let voters = Set::from_vec(
                std::iter::once(config.id.clone())
                    .chain(others.iter().map(|id| (*id).to_owned()))
                    .collect(),
            );
            state.metadata.coordination.last_committed = voters.clone();
            state.metadata.coordination.last_accepted = voters;
            change(&mut state);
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
    assert!(!rig.stand.handing_on(&rig.follower));
    rig.fire();
    assert!(
        !rig.stand.handing_on(&rig.follower),
        "standing is not leading"
    );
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
    assert!(rig.stand.handing_on(&rig.follower), "a leader hands on");
    let published = published_state(&outs);
    assert_eq!(
        (published.version, published.metadata.coordination.term),
        (VERSION + 1, TERM + 1),
        "the whole elected state, deflated, as the follower reads it"
    );
    assert!(
        rig.ask(3, JOIN, &join_body(&j1, &local, TERM + 1)),
        "a caretaker answers a join itself"
    );
    let refused = rig.outs();
    assert!(
        matches!(
            refused.first(),
            Some(Out::Reply { request: RequestId(3), result: Err(r) })
                if r.message == "this node takes no joiner until its election state is committed"
        ),
        "{refused:?}"
    );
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
    assert!(
        rig.stand.handing_on(&rig.follower),
        "until it follows the new manager"
    );
    let check = encode(MAX_MESSAGE_BYTES, |o| {
        oss_stock_coordination::wire::FollowerCheckRequest {
            parent: TaskId::EMPTY,
            term: TERM + 2,
            sender: j1.clone(),
        }
        .write(o)
    })
    .unwrap();
    assert!(!rig.ask(4, oss_stock_coordination::actions::FOLLOWER_CHECK, &check));
    rig.follower.request(
        rig.now,
        RequestId(4),
        oss_stock_coordination::actions::FOLLOWER_CHECK,
        &check,
    );
    assert!(
        rig.stand.handing_on(&rig.follower),
        "following j1 is not yet holding its state: other Java nodes may not either"
    );
    let mut own = published.clone();
    own.version = VERSION + 2;
    rig.follower.applier_mut().install(Arc::new(own.clone()));
    assert!(
        rig.stand.handing_on(&rig.follower),
        "a state of the term it led in"
    );
    let mut next = own;
    next.version = VERSION + 3;
    next.metadata.coordination.term = TERM + 2;
    next.nodes.cluster_manager = Some("j1".into());
    rig.follower.applier_mut().install(Arc::new(next));
    assert!(
        !rig.stand.handing_on(&rig.follower),
        "applied j1's state: unknown actions are not found again"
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
    rig.answer(refused, pre_vote(TERM));
    assert!(
        rig.outs().is_empty(),
        "an answer to a call before the hand-back is dropped"
    );
    assert!(!rig.follower.suspended());
    assert_eq!(rig.follower.current_term(), TERM);
    rig.fire();
    assert!(rig.stand.holds(), "and the next firing stands again");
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
    let publication = sent(&rig.outs(), PUBLISH_STATE)[0];
    let deadline = rig.stand.next_wake().expect("the publish timeout");
    assert_eq!(deadline, rig.now + super::PUBLISH_TIMEOUT);
    rig.now = deadline;
    rig.stand.tick(&mut rig.follower, rig.now);
    assert!(rig.stand.holds(), "a failed publication keeps the term");
    assert!(rig.stand.next_wake().is_some(), "the timer runs again");
    assert_eq!(sent(&rig.outs(), COMMIT_STATE).len(), 0);
    let late = encode(MAX_MESSAGE_BYTES, |o| {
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
    rig.answer(publication, late);
    assert!(
        sent(&rig.outs(), COMMIT_STATE).is_empty(),
        "a late answer commits nothing"
    );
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

#[test]
fn a_failed_write_on_a_join_answers_the_join() {
    let mut rig = Rig::new("stand-join-halt");
    rig.fire();
    let pre = sent(&rig.outs(), REQUEST_PRE_VOTE)[0];
    rig.answer(pre, pre_vote(TERM));
    rig.outs();
    // The win's publication cannot be written.
    let dir = rig._dir.0.clone();
    std::fs::remove_file(dir.join("manifest.st")).unwrap();
    std::fs::create_dir(dir.join("manifest.st")).unwrap();
    std::fs::write(dir.join("manifest.st").join("x"), b"x").unwrap();
    let local = rig.follower.local().clone();
    let j1 = rig.j1.clone();
    assert!(rig.ask(7, JOIN, &join_body(&j1, &local, TERM + 1)));
    let outs = rig.outs();
    assert!(
        matches!(
            outs.first(),
            Some(Out::Reply { request: RequestId(7), result: Err(r) })
                if r.kind == RejectionKind::IllegalState && r.message.contains("manifest.st")
        ),
        "{outs:?}"
    );
    assert!(sent(&outs, PUBLISH_STATE).is_empty());
    assert!(rig.follower.halted().is_some());
}

fn published_state(outs: &[Out]) -> oss_stock_cluster_state::ClusterState {
    let body = outs
        .iter()
        .find_map(|out| match out {
            Out::Send { action, body, .. } if *action == PUBLISH_STATE => Some(body.clone()),
            _ => None,
        })
        .expect("a publication");
    let (_, payload) = oss_stock_coordination::wire::read_state_payload(&body, 1 << 24).unwrap();
    let publication = oss_stock_coordination::wire::Publication::from_payload(payload).unwrap();
    assert!(publication.is_full());
    let customs = oss_stock_cluster_state::customs::registry();
    let ctx = oss_stock_cluster_state::WireCtx::new(WireVersion::SHELL, &customs).unwrap();
    oss_stock_cluster_state::ClusterState::from_bytes(publication.state(), &ctx).unwrap()
}

#[path = "stand_route_tests.rs"]
mod route;

#[path = "stand_admit_tests.rs"]
mod admit;

#[path = "stand_lead_tests.rs"]
mod lead;

#[path = "stand_pending_tests.rs"]
mod pending;

#[path = "stand_delete_tests.rs"]
mod delete;
