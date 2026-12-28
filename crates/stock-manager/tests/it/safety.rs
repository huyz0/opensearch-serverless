//! `CoordinationStateTestCluster.runRandomly` at 3.10.0: nodes exchange
//! start-joins, joins, publications and commits in a random order, some
//! restart and change roles, and at the end every term has one publisher
//! and every (term, version) one state.

use std::collections::{HashMap, HashSet};

use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{Join, PublishResponse};
use oss_stock_manager::state::term_of;
use oss_stock_manager::{
    CoordinationError, CoordinationState, DefaultElectionStrategy, InMemoryPersistedState,
};
use oss_transport::node::{DiscoveryNode, NodeRole};

use crate::support::{Rng, node_with_ephemeral, state, value};

#[derive(Clone)]
enum Payload {
    StartJoin(i64),
    Join(Box<Join>),
    Publish(Box<ClusterState>),
    Accepted(PublishResponse),
    Commit(i64, i64),
}

#[derive(Clone)]
struct Message {
    source: DiscoveryNode,
    target: DiscoveryNode,
    payload: Payload,
}

type Cs = CoordinationState<InMemoryPersistedState, DefaultElectionStrategy>;

struct ClusterNode {
    local: DiscoveryNode,
    // Taken out while a restart rebuilds the state over it.
    state: Option<Cs>,
    restarts: u32,
}

impl ClusterNode {
    fn new(local: DiscoveryNode) -> Self {
        let empty = Set::default();
        let persisted = InMemoryPersistedState::new(0, state(0, 0, &local, &empty, &empty, 0));
        Self {
            state: Some(CoordinationState::new(
                local.clone(),
                persisted,
                DefaultElectionStrategy,
            )),
            local,
            restarts: 0,
        }
    }

    fn cs(&mut self) -> &mut Cs {
        self.state.as_mut().expect("a state")
    }

    fn reboot(&mut self, rng: &mut Rng) {
        // The Java's reboot may replace an ineligible node's persisted state,
        // but its registry keeps the old one, so nothing is lost: a node
        // that voted while eligible must not forget it after a role change.
        let persisted = self.state.take().expect("a state").into_persisted();
        let eligible = oss_stock_coordination::is_cluster_manager_eligible(&self.local);
        let manager = if rng.coin() { !eligible } else { eligible };
        self.restarts += 1;
        let ephemeral = format!("{}-eph{}", self.local.id, self.restarts);
        let mut local = node_with_ephemeral(&self.local.id, &ephemeral, manager);
        if !manager {
            local.roles = vec![NodeRole::data()];
        }
        self.local = local.clone();
        self.state = Some(CoordinationState::new(
            local,
            persisted,
            DefaultElectionStrategy,
        ));
    }

    fn set_initial_state(
        &mut self,
        initial: &Set<String>,
        value: i64,
    ) -> Result<(), CoordinationError> {
        let local = self.local.clone();
        let mut s = self.cs().last_accepted().clone();
        let template = state(0, s.version, &local, initial, initial, value);
        s.metadata = template.metadata;
        s.state_uuid = template.state_uuid;
        self.cs().set_initial_state(s)
    }
}

struct Cluster {
    nodes: Vec<ClusterNode>,
    messages: Vec<Message>,
    // Every publication and commit sent, kept when a delivered message is
    // dropped from `messages`.
    history: Vec<Message>,
    initial: Set<String>,
    initial_value: i64,
    rng: Rng,
}

impl Cluster {
    fn new(seed: u64, count: usize) -> Self {
        let rng = Rng::new(seed);
        let nodes: Vec<ClusterNode> = (0..count)
            .map(|i| {
                let id = format!("node_{i}");
                ClusterNode::new(node_with_ephemeral(&id, &format!("{id}-eph0"), true))
            })
            .collect();
        let mut cluster = Self {
            nodes,
            messages: Vec::new(),
            history: Vec::new(),
            initial: Set::default(),
            initial_value: 0,
            rng,
        };
        cluster.initial = cluster.random_config();
        cluster.initial_value = i64::try_from(cluster.rng.next() >> 2).expect("small");
        cluster
    }

    fn random_config(&mut self) -> Set<String> {
        let size = usize::try_from(
            self.rng
                .between(1, i64::try_from(self.nodes.len()).expect("few")),
        )
        .expect("positive");
        let mut ids: Vec<String> = self.nodes.iter().map(|n| n.local.id.clone()).collect();
        while ids.len() > size {
            let i = self.rng.index(ids.len());
            ids.remove(i);
        }
        Set::from_vec(ids)
    }

    fn broadcast(&mut self, source: &DiscoveryNode, payload: Payload) {
        if matches!(payload, Payload::Publish(_) | Payload::Commit(..)) {
            self.history.push(Message {
                source: source.clone(),
                target: source.clone(),
                payload: payload.clone(),
            });
        }
        for n in &self.nodes {
            self.messages.push(Message {
                source: source.clone(),
                target: n.local.clone(),
                payload: payload.clone(),
            });
        }
    }

    fn apply(&mut self, message: Message) -> Result<(), CoordinationError> {
        let Some(at) = self
            .nodes
            .iter()
            .position(|n| n.local.ephemeral_id == message.target.ephemeral_id)
        else {
            return Ok(());
        };
        let reply = |payload| Message {
            source: message.target.clone(),
            target: message.source.clone(),
            payload,
        };
        match message.payload.clone() {
            Payload::StartJoin(term) => {
                let join = self.nodes[at]
                    .cs()
                    .handle_start_join(&message.source, term)?;
                self.messages.push(reply(Payload::Join(Box::new(join))));
            }
            Payload::Join(join) => {
                self.nodes[at].cs().handle_join(&join)?;
            }
            Payload::Publish(s) => {
                let response = self.nodes[at].cs().handle_publish_request(*s)?;
                self.messages.push(reply(Payload::Accepted(response)));
            }
            Payload::Accepted(response) => {
                if let Some(commit) = self.nodes[at]
                    .cs()
                    .handle_publish_response(&message.source, response)?
                {
                    let target = message.target.clone();
                    self.broadcast(&target, Payload::Commit(commit.term, commit.version));
                }
            }
            Payload::Commit(term, version) => self.nodes[at].cs().handle_commit(term, version)?,
        }
        Ok(())
    }

    fn step(
        &mut self,
        next_term: &mut i64,
        max_term: i64,
        races: bool,
    ) -> Result<(), CoordinationError> {
        let new_term = if races {
            self.rng.rarely() && self.rng.rarely()
        } else {
            self.rng.rarely()
        };
        if new_term && *next_term < max_term {
            let term = if self.rng.rarely() {
                self.rng.between(0, max_term + 1)
            } else {
                *next_term += 1;
                *next_term - 1
            };
            let i = self.rng.index(self.nodes.len());
            let source = self.nodes[i].local.clone();
            self.broadcast(&source, Payload::StartJoin(term));
            if races && self.rng.coin() {
                // A second candidate in the same term, as after a lost leader.
                let j = self.rng.index(self.nodes.len());
                let rival = self.nodes[j].local.clone();
                self.broadcast(&rival, Payload::StartJoin(term));
            }
        } else if self.rng.rarely() {
            let i = self.rng.index(self.nodes.len());
            let (initial, value) = (self.initial.clone(), self.initial_value);
            self.nodes[i].set_initial_state(&initial, value)?;
        } else if self.rng.rarely() && self.rng.rarely() {
            let i = self.rng.index(self.nodes.len());
            let mut rng = Rng::new(self.rng.next());
            self.nodes[i].reboot(&mut rng);
        } else if self.rng.rarely() {
            let won: Vec<usize> = (0..self.nodes.len())
                .filter(|&i| {
                    self.nodes[i]
                        .state
                        .as_ref()
                        .is_some_and(|s| s.election_won())
                })
                .collect();
            if !won.is_empty() {
                let i = won[self.rng.index(won.len())];
                let term = if self.rng.rarely() {
                    self.rng.between(0, max_term + 1)
                } else {
                    self.nodes[i].cs().current_term()
                };
                let version = if self.rng.rarely() {
                    self.rng.between(0, 5)
                } else {
                    self.nodes[i].cs().last_published_version() + 1
                };
                let accepted = if self.rng.rarely() {
                    self.random_config()
                } else {
                    self.nodes[i].cs().last_accepted_configuration().clone()
                };
                let local = self.nodes[i].local.clone();
                let committed = self.nodes[i].cs().last_committed_configuration().clone();
                let v = i64::try_from(self.rng.next() >> 2).expect("small");
                let s = state(term, version, &local, &committed, &accepted, v);
                self.nodes[i].cs().handle_client_value(&s)?;
                self.broadcast(&local, Payload::Publish(Box::new(s)));
            }
        } else if !self.messages.is_empty() {
            let at = self.rng.index(self.messages.len());
            // The Java's runs redeliver every message forever; races drop a
            // delivered one unless it is duplicated, so elections finish.
            let m = if races && !self.rng.rarely() {
                self.messages.swap_remove(at)
            } else {
                self.messages[at].clone()
            };
            self.apply(m)?;
        }
        Ok(())
    }

    /// Runs the steps, checks the outcome, and says how many terms had a
    /// committed publication.
    fn run(&mut self, max_term: i64, races: bool) -> usize {
        let mut next_term = 1;
        for _ in 0..10_000 {
            match self.step(&mut next_term, max_term, races) {
                Ok(()) | Err(CoordinationError::Rejected(_)) => {}
                Err(CoordinationError::Persist(e)) => panic!("in-memory persist failed: {e}"),
            }
            for n in &self.nodes {
                assert!(n.state.as_ref().expect("a state").invariant_holds());
            }
        }
        self.check();
        self.history
            .iter()
            .filter_map(|m| match m.payload {
                Payload::Commit(term, _) => Some(term),
                _ => None,
            })
            .collect::<HashSet<_>>()
            .len()
    }

    fn check(&self) {
        let mut publishers: HashMap<i64, HashSet<String>> = HashMap::new();
        let mut states: HashMap<(i64, i64), HashSet<(String, i64)>> = HashMap::new();
        for m in &self.history {
            if let Payload::Publish(s) = &m.payload {
                publishers
                    .entry(term_of(s))
                    .or_default()
                    .insert(m.source.ephemeral_id.clone());
                states
                    .entry((term_of(s), s.version))
                    .or_default()
                    .insert((s.state_uuid.clone(), value(s)));
            }
        }
        for (term, sources) in publishers {
            assert_eq!(
                sources.len(),
                1,
                "several managers {sources:?} for term {term}"
            );
        }
        for (key, found) in states {
            assert_eq!(found.len(), 1, "several states {found:?} for {key:?}");
        }
    }
}

#[test]
fn one_manager_and_one_state_per_term_and_version() {
    for seed in 1..=40u64 {
        let count = usize::try_from(seed % 5 + 1).expect("small");
        Cluster::new(seed, count).run(4, false);
    }
}

/// The Java's runs reach only four terms and rarely put two candidates in
/// one; these runs reach many terms and often race two candidates, and
/// must commit in several terms to count.
#[test]
fn the_same_holds_over_many_terms_with_rival_candidates() {
    let mut committed_terms = 0;
    for seed in 100..=160u64 {
        let count = usize::try_from(seed % 4 + 2).expect("small");
        committed_terms += Cluster::new(seed, count).run(200, true);
    }
    assert!(
        committed_terms >= 200,
        "only {committed_terms} terms committed"
    );
}
