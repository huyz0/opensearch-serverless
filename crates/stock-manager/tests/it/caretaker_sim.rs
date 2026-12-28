//! A bus of one Rust caretaker and Java-shaped voters.

use std::collections::VecDeque;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{ApplyCommitRequest, Join, StartJoinRequest};
use oss_stock_manager::caretaker::{Caretaker, Effect};
use oss_stock_manager::state::term_of;
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, InMemoryPersistedState, PreVoteAnswerer,
    PreVoteResponse,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::support::{config, state};

/// A node with an address of its own, so no two conflict.
pub(crate) fn node(id: &str, manager: bool) -> DiscoveryNode {
    let mut node = crate::support::node(id, manager);
    node.address.port = 9300 + id.bytes().map(i32::from).sum::<i32>();
    node
}

pub(crate) type State = CoordinationState<InMemoryPersistedState, DefaultElectionStrategy>;

/// A Java node, as far as an election needs: it votes when asked, accepts
/// publications, and stands only when a start-join names it.
pub(crate) struct JavaNode {
    pub(crate) node: DiscoveryNode,
    pub(crate) state: State,
    pub(crate) leader: bool,
    pub(crate) following: Option<DiscoveryNode>,
    pub(crate) joiners: Vec<DiscoveryNode>,
}

impl JavaNode {
    pub(crate) fn response(&self) -> PreVoteResponse {
        PreVoteResponse {
            current_term: self.state.current_term(),
            last_accepted_term: self.state.last_accepted_term(),
            last_accepted_version: self.state.last_accepted_version(),
        }
    }
}

#[expect(clippy::large_enum_variant, reason = "a test bus of a few messages")]
pub(crate) enum Message {
    StartJoin(DiscoveryNode, StartJoinRequest),
    Join(DiscoveryNode, Join),
    Publish(DiscoveryNode, DiscoveryNode, Box<ClusterState>),
    PublishAnswer(
        DiscoveryNode,
        DiscoveryNode,
        oss_stock_coordination::wire::PublishWithJoinResponse,
    ),
    Commit(DiscoveryNode, ApplyCommitRequest),
}

pub(crate) struct Cluster {
    pub(crate) rust: Caretaker<InMemoryPersistedState, DefaultElectionStrategy>,
    pub(crate) java: Vec<JavaNode>,
    pub(crate) bus: VecDeque<Message>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) refused_joins: usize,
}

pub(crate) fn uuids() -> Box<dyn FnMut() -> String + Send> {
    let mut next = 0_u64;
    Box::new(move || {
        next += 1;
        format!("caretaker-{next}")
    })
}

impl Cluster {
    /// A Rust voter at (term, version) and Java voters at an older version.
    pub(crate) fn new(java: &[&str], rust_version: i64, java_version: i64) -> Self {
        let rust_node = node("rust", true);
        let mut ids: Vec<&str> = vec!["rust"];
        ids.extend_from_slice(java);
        let voters = config(&ids);
        let all: Vec<DiscoveryNode> = ids.iter().map(|id| node(id, true)).collect();
        let with_nodes = |version: i64, local: &DiscoveryNode| {
            let mut s = state(2, version, local, &voters, &voters, version);
            for n in &all {
                s.nodes.nodes.insert(n.id.clone(), n.clone());
            }
            s
        };
        let rust_state = with_nodes(rust_version, &rust_node);
        let rust = Caretaker::new(
            CoordinationState::new(
                rust_node.clone(),
                InMemoryPersistedState::new(2, rust_state),
                DefaultElectionStrategy,
            ),
            rust_node,
            uuids(),
        );
        let java = java
            .iter()
            .map(|id| {
                let n = node(id, true);
                let s = with_nodes(java_version, &n);
                JavaNode {
                    node: n.clone(),
                    state: CoordinationState::new(
                        n,
                        InMemoryPersistedState::new(2, s),
                        DefaultElectionStrategy,
                    ),
                    leader: false,
                    following: None,
                    joiners: Vec::new(),
                }
            })
            .collect();
        let mut cluster = Self {
            rust,
            java,
            bus: VecDeque::new(),
            effects: Vec::new(),
            refused_joins: 0,
        };
        let discovered = cluster.java.iter().map(|j| j.node.clone()).collect();
        cluster.rust.discovered(discovered);
        cluster
    }

    pub(crate) fn rust_node(&self) -> DiscoveryNode {
        node("rust", true)
    }

    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.java.iter().position(|j| j.node.id == id)
    }

    pub(crate) fn java_index(&self, id: &str) -> usize {
        self.java
            .iter()
            .position(|j| j.node.id == id)
            .expect("a java node")
    }

    /// Carries the caretaker's effects onto the bus; pre-votes are
    /// answered at once.
    pub(crate) fn drain_rust(&mut self) {
        while let Some(effect) = self.rust.poll() {
            match &effect {
                Effect::PreVote { to, request } => {
                    let Some(i) = self.find(&to.id) else {
                        self.effects.push(effect);
                        continue; // a node that is down
                    };
                    let java = &self.java[i];
                    let answer = PreVoteAnswerer::new(java.response(), java.following.clone())
                        .answer(request);
                    let from = java.node.clone();
                    if let Ok(answer) = answer {
                        self.rust
                            .pre_vote_answer(&from, answer)
                            .expect("no write fails");
                    }
                }
                Effect::StartJoin { to, request } => {
                    self.bus
                        .push_back(Message::StartJoin(to.clone(), (**request).clone()));
                }
                Effect::Join { to, join } => {
                    self.bus
                        .push_back(Message::Join(to.clone(), (**join).clone()));
                }
                Effect::Publish { to, state } => {
                    for target in to {
                        self.bus.push_back(Message::Publish(
                            self.rust_node(),
                            target.clone(),
                            state.clone(),
                        ));
                    }
                }
                Effect::Commit { to, commit } => {
                    for target in to {
                        self.bus
                            .push_back(Message::Commit(target.clone(), (**commit).clone()));
                    }
                }
                _ => {}
            }
            self.effects.push(effect);
        }
    }

    pub(crate) fn run(&mut self) {
        self.drain_rust();
        let mut steps = 0;
        while let Some(message) = self.bus.pop_front() {
            steps += 1;
            assert!(steps < 10_000, "the run settles");
            self.deliver(message);
            self.drain_rust();
        }
    }

    pub(crate) fn deliver(&mut self, message: Message) {
        match message {
            Message::StartJoin(to, request) => {
                if to.id == "rust" {
                    self.rust.start_join(&request).ok();
                    return;
                }
                let Some(i) = self.find(&to.id) else {
                    return; // a node that is down
                };
                if let Ok(join) = self.java[i]
                    .state
                    .handle_start_join(&request.source, request.term)
                {
                    self.java[i].leader = false;
                    self.bus
                        .push_back(Message::Join(request.source.clone(), join));
                }
            }
            Message::Join(to, join) => {
                if to.id == "rust" {
                    self.rust.join(&join).ok();
                    return;
                }
                let Some(i) = self.find(&to.id) else {
                    return; // a node that is down
                };
                let java = &mut self.java[i];
                // `ensureTermAtLeast`: a vote of a newer term moves the
                // node there, voting for itself.
                if java.state.current_term() < join.term {
                    let local = java.node.clone();
                    if let Ok(own) = java.state.handle_start_join(&local, join.term) {
                        java.leader = false;
                        if java.state.handle_join(&own).is_ok() {
                            java.joiners.push(local);
                        }
                    }
                }
                match java.state.handle_join(&join) {
                    Ok(_) => java.joiners.push(join.source.clone()),
                    Err(_) => self.refused_joins += 1,
                }
                if java.state.election_won() && !java.leader {
                    java.leader = true;
                    self.java_publishes(i);
                }
            }
            Message::Publish(from, to, published) => {
                if to.id == "rust" {
                    if let Ok(answer) = self.rust.publish_request(&from, *published) {
                        self.bus.push_back(Message::PublishAnswer(to, from, answer));
                    }
                    return;
                }
                let Some(i) = self.find(&to.id) else {
                    return; // a node that is down
                };
                let java = &mut self.java[i];
                let mut join = None;
                if java.state.current_term() < term_of(&published) {
                    join = java
                        .state
                        .handle_start_join(&from, term_of(&published))
                        .ok();
                }
                if let Ok(publish) = java.state.handle_publish_request(*published) {
                    if from.id != java.node.id {
                        java.leader = false;
                        java.following = Some(from.clone());
                    }
                    self.bus.push_back(Message::PublishAnswer(
                        to,
                        from,
                        oss_stock_coordination::wire::PublishWithJoinResponse { publish, join },
                    ));
                }
            }
            Message::PublishAnswer(from, to, answer) => {
                if to.id == "rust" {
                    self.rust.publish_response(&from, answer).ok();
                    return;
                }
                let Some(i) = self.find(&to.id) else {
                    return; // a node that is down
                };
                let java = &mut self.java[i];
                if let Ok(Some(commit)) = java.state.handle_publish_response(&from, answer.publish)
                {
                    let mut targets: Vec<DiscoveryNode> =
                        self.java.iter().map(|j| j.node.clone()).collect();
                    targets.push(self.rust_node());
                    for target in targets {
                        self.bus.push_back(Message::Commit(target, commit.clone()));
                    }
                }
            }
            Message::Commit(to, commit) => {
                if to.id == "rust" {
                    self.rust.apply_commit(&commit).ok();
                    return;
                }
                let Some(i) = self.find(&to.id) else {
                    return; // a node that is down
                };
                self.java[i]
                    .state
                    .handle_commit(commit.term, commit.version)
                    .ok();
            }
        }
    }

    /// A Java node that won publishes its last accepted state in its term.
    pub(crate) fn java_publishes(&mut self, i: usize) {
        let java = &mut self.java[i];
        let mut next = java.state.last_accepted().clone();
        next.metadata.coordination.term = java.state.current_term();
        next.version += 1;
        next.nodes.cluster_manager = Some(java.node.id.clone());
        java.state
            .handle_client_value(&next)
            .expect("a client value");
        let from = java.node.clone();
        let mut targets: Vec<DiscoveryNode> = self.java.iter().map(|j| j.node.clone()).collect();
        targets.push(self.rust_node());
        for target in targets {
            self.bus.push_back(Message::Publish(
                from.clone(),
                target,
                Box::new(next.clone()),
            ));
        }
    }

    /// A Java node stands, as its own election timer would have it.
    pub(crate) fn java_stands(&mut self, id: &str) {
        let i = self.java_index(id);
        let source = self.java[i].node.clone();
        let term = self.java[i]
            .state
            .current_term()
            .max(self.rust.coordination().current_term())
            + 1;
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source,
            term,
        };
        let mut targets: Vec<DiscoveryNode> = self.java.iter().map(|j| j.node.clone()).collect();
        targets.push(self.rust_node());
        for target in targets {
            self.bus
                .push_back(Message::StartJoin(target, request.clone()));
        }
    }

    pub(crate) fn leaders(&self) -> Vec<String> {
        self.java
            .iter()
            .filter(|j| j.leader)
            .map(|j| j.node.id.clone())
            .collect()
    }
}
