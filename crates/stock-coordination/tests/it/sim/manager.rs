//! A scripted cluster manager that behaves as a Java 3.10.0 one does
//! towards a follower: it answers peers requests and leader checks,
//! validates and adds a joining node, publishes in two phases (a diff when
//! the follower has the base, the full state otherwise or when the diff is
//! refused), and runs the followers checker with
//! `cluster.fault_detection.follower_check.*`.

use std::collections::BTreeMap;

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS,
    VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, JoinRequest, PeersResponse, Publication,
    PublishWithJoinResponse, Rejection, RejectionKind, decode, encode, write_state_payload,
};
use oss_stock_coordination::{CallFailure, CheckSettings, Millis};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::toy::ToyState;

/// What the manager sends.
#[derive(Debug)]
pub struct Outgoing {
    /// The ephemeral id of the node it goes to.
    pub to: String,
    pub call: u64,
    pub action: &'static str,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Purpose {
    Validate {
        joiner: Box<DiscoveryNode>,
        join_call: u64,
    },
    Publish {
        node: String,
        version: i64,
        full: bool,
    },
    Commit {
        node: String,
        version: i64,
    },
    Check {
        node: String,
    },
}

#[derive(Debug, Default)]
struct Track {
    failures: u32,
    next_at: Millis,
    in_flight: bool,
}

/// The scripted manager.
#[derive(Debug)]
pub struct Manager {
    pub node: DiscoveryNode,
    pub alive: bool,
    pub leading: bool,
    pub state: ToyState,
    pub check: CheckSettings,
    tracks: BTreeMap<String, Track>,
    calls: BTreeMap<u64, (Purpose, Option<Millis>)>,
    next_call: u64,
    /// The state published before the current one: a node it named gets
    /// a diff from it (`PublicationTransportHandler`'s `previousState`).
    previous: Option<ToyState>,
    /// Joins waiting for the joiner to commit a state naming it:
    /// (joiner's ephemeral id, the follower's request id).
    waiting_joins: Vec<(String, u64)>,
    /// Answers to the follower's requests, ready to send: (request, result).
    pub replies: Vec<(u64, Result<Vec<u8>, Rejection>)>,
    pub outgoing: Vec<Outgoing>,
    /// When each node was removed, and why.
    pub removed: Vec<(String, Millis, &'static str)>,
    /// Join refusals sent, with their messages.
    pub refused_joins: Vec<String>,
}

impl Manager {
    pub fn new(node: DiscoveryNode, state: ToyState, check: CheckSettings) -> Self {
        Self {
            node,
            alive: true,
            leading: false,
            state,
            check,
            tracks: BTreeMap::new(),
            calls: BTreeMap::new(),
            next_call: 1,
            previous: None,
            waiting_joins: Vec::new(),
            replies: Vec::new(),
            outgoing: Vec::new(),
            removed: Vec::new(),
            refused_joins: Vec::new(),
        }
    }

    pub fn has(&self, ephemeral: &str) -> bool {
        self.state
            .nodes
            .iter()
            .any(|node| node.ephemeral_id == ephemeral)
    }

    fn send(
        &mut self,
        action: &'static str,
        purpose: Purpose,
        deadline: Option<Millis>,
        body: Vec<u8>,
    ) {
        let call = self.next_call;
        self.next_call += 1;
        let to = match &purpose {
            Purpose::Validate { joiner, .. } => joiner.ephemeral_id.clone(),
            Purpose::Publish { node, .. }
            | Purpose::Commit { node, .. }
            | Purpose::Check { node } => node.clone(),
        };
        self.calls.insert(call, (purpose, deadline));
        self.outgoing.push(Outgoing {
            to,
            call,
            action,
            body,
        });
    }

    /// A request from the follower.
    pub fn request(&mut self, now: Millis, request: u64, action: &str, body: &[u8]) {
        let result = match action {
            REQUEST_PEERS => {
                let response = PeersResponse {
                    cluster_manager: if self.leading {
                        Some(self.node.clone())
                    } else {
                        self.leader()
                    },
                    known_peers: Vec::new(),
                    term: self.state.term,
                };
                Ok(encode(1 << 20, |out| response.write(out)).unwrap())
            }
            JOIN => return self.on_join(now, request, body),
            LEADER_CHECK if self.leading => {
                let check = decode(
                    body,
                    "leader check",
                    oss_stock_coordination::wire::LeaderCheckRequest::read,
                )
                .unwrap();
                if self.has(&check.sender.ephemeral_id) {
                    Ok(Vec::new())
                } else {
                    Err(Rejection::coordination(format!(
                        "rejecting leader check since [{}] has been removed from the cluster",
                        check.sender.name
                    )))
                }
            }
            LEADER_CHECK => Err(Rejection::coordination(
                "rejecting leader check sent to a node that is no longer the cluster-manager"
                    .into(),
            )),
            _ => Err(Rejection {
                kind: RejectionKind::IllegalState,
                message: format!("no handler for [{action}]"),
            }),
        };
        self.replies.push((request, result));
    }

    fn leader(&self) -> Option<DiscoveryNode> {
        let id = self.state.manager.as_ref()?;
        self.state.nodes.iter().find(|node| &node.id == id).cloned()
    }

    fn on_join(&mut self, _now: Millis, request: u64, body: &[u8]) {
        let join = decode(body, "join", JoinRequest::read).unwrap();
        if !self.leading {
            self.replies.push((
                request,
                Err(Rejection::coordination(
                    "join target is not the cluster-manager".into(),
                )),
            ));
            return;
        }
        if self.has(&join.source.ephemeral_id) {
            self.replies.push((request, Ok(Vec::new())));
            return;
        }
        // The manager's state as it is, without the joiner
        // (`JoinHelper.sendValidateJoinRequest`).
        let body = encode(1 << 20, |out| {
            write_state_payload(out, &TaskId::EMPTY, &self.state.bytes())
        })
        .unwrap();
        self.send(
            VALIDATE_COMPRESSED_JOIN,
            Purpose::Validate {
                joiner: Box::new(join.source),
                join_call: request,
            },
            None,
            body,
        );
    }

    /// Bumps the version (a metadata change) and publishes it.
    pub fn update(&mut self, now: Millis) {
        self.state.version += 1;
        self.state.uuid = format!(
            "{}-{}-{}",
            self.node.name, self.state.term, self.state.version
        );
        self.publish(now);
    }

    /// Publishes the current state to every other node.
    pub fn publish(&mut self, now: Millis) {
        let targets: Vec<DiscoveryNode> = self
            .state
            .nodes
            .iter()
            .filter(|node| node.ephemeral_id != self.node.ephemeral_id)
            .cloned()
            .collect();
        for node in targets {
            if !self.tracks.contains_key(&node.ephemeral_id) {
                self.tracks.insert(
                    node.ephemeral_id.clone(),
                    Track {
                        next_at: now,
                        ..Track::default()
                    },
                );
            }
            let full = !self.previous.as_ref().is_some_and(|previous| {
                previous
                    .nodes
                    .iter()
                    .any(|known| known.ephemeral_id == node.ephemeral_id)
            });
            self.publish_to(&node.ephemeral_id, full, now);
        }
        self.previous = Some(self.state.clone());
        self.tracks.retain(|eph, _| {
            self.state
                .nodes
                .iter()
                .any(|node| &node.ephemeral_id == eph)
        });
    }

    fn publish_to(&mut self, ephemeral: &str, full: bool, now: Millis) {
        let publication = match (full, &self.previous) {
            (false, Some(base)) => Publication::diff(&self.state.diff_bytes(&base.uuid)),
            _ => Publication::full(&self.state.bytes()),
        };
        let body = encode(1 << 22, |out| {
            write_state_payload(out, &TaskId::EMPTY, publication.payload())
        })
        .unwrap();
        self.send(
            PUBLISH_STATE,
            Purpose::Publish {
                node: ephemeral.to_owned(),
                version: self.state.version,
                full: publication.is_full(),
            },
            Some(now + 30_000),
            body,
        );
    }

    /// A failover: this manager wins term `term` with the state it holds.
    pub fn take_over(&mut self, now: Millis, term: i64, mut state: ToyState) {
        self.leading = true;
        state.term = term;
        state.manager = Some(self.node.id.clone());
        state.version += 1;
        state.uuid = format!("{}-{}-{}", self.node.name, term, state.version);
        // Diffs go from the state this manager held before.
        self.previous = Some(std::mem::replace(&mut self.state, state));
        self.publish(now);
    }

    /// The answer to one of this manager's calls.
    pub fn answered(&mut self, now: Millis, call: u64, result: Result<Vec<u8>, CallFailure>) {
        let Some((purpose, _)) = self.calls.remove(&call) else {
            return;
        };
        if !self.alive {
            return;
        }
        match purpose {
            Purpose::Validate { joiner, join_call } => match result {
                Ok(_) => {
                    self.state.nodes.push((*joiner).clone());
                    self.waiting_joins
                        .push((joiner.ephemeral_id.clone(), join_call));
                    self.update(now);
                }
                Err(failure) => {
                    let rejection = match failure {
                        CallFailure::Remote(rejection) => rejection,
                        other => Rejection::coordination(format!("validation failed: {other:?}")),
                    };
                    self.refused_joins.push(rejection.message.clone());
                    self.replies.push((join_call, Err(rejection)));
                }
            },
            Purpose::Publish {
                node,
                version,
                full,
            } => match result {
                Ok(body) => {
                    let response =
                        decode(&body, "publish response", PublishWithJoinResponse::read).unwrap();
                    assert_eq!(response.publish.version, version);
                    if version == self.state.version {
                        let commit = ApplyCommitRequest {
                            parent: TaskId::EMPTY,
                            source: self.node.clone(),
                            term: self.state.term,
                            version,
                        };
                        let body = encode(1 << 20, |out| commit.write(out)).unwrap();
                        self.send(
                            COMMIT_STATE,
                            Purpose::Commit { node, version },
                            Some(now + 30_000),
                            body,
                        );
                    }
                }
                Err(CallFailure::Remote(rejection))
                    if rejection.kind == RejectionKind::IncompatibleVersion && !full =>
                {
                    self.publish_to(&node, true, now);
                }
                Err(_) => {}
            },
            Purpose::Commit { node, version } => {
                if result.is_ok() && version == self.state.version {
                    let (done, waiting): (Vec<_>, Vec<_>) = self
                        .waiting_joins
                        .drain(..)
                        .partition(|(eph, _)| *eph == node);
                    self.waiting_joins = waiting;
                    for (_, join_call) in done {
                        self.replies.push((join_call, Ok(Vec::new())));
                    }
                }
            }
            Purpose::Check { node } => {
                let Some(track) = self.tracks.get_mut(&node) else {
                    return;
                };
                track.in_flight = false;
                match result {
                    Ok(_) => {
                        track.failures = 0;
                        track.next_at = now + self.check.interval;
                    }
                    Err(CallFailure::Disconnected) => self.remove(&node, now, "disconnected"),
                    Err(_) => {
                        track.failures += 1;
                        if track.failures >= self.check.retry_count {
                            self.remove(&node, now, "followers check retry count exceeded");
                        } else {
                            track.next_at = now + self.check.interval;
                        }
                    }
                }
            }
        }
    }

    /// The connection to `ephemeral` dropped.
    pub fn disconnected(&mut self, now: Millis, ephemeral: &str) {
        if self.leading && self.tracks.contains_key(ephemeral) {
            self.remove(ephemeral, now, "disconnected");
        }
    }

    fn remove(&mut self, ephemeral: &str, now: Millis, why: &'static str) {
        self.tracks.remove(ephemeral);
        self.state
            .nodes
            .retain(|node| node.ephemeral_id != ephemeral);
        self.removed.push((ephemeral.to_owned(), now, why));
        self.update(now);
    }

    pub fn next_wake(&self) -> Option<Millis> {
        if !self.alive || !self.leading {
            return None;
        }
        let checks = self
            .tracks
            .values()
            .filter(|t| !t.in_flight)
            .map(|t| t.next_at);
        let deadlines = self.calls.values().filter_map(|(_, at)| *at);
        checks.chain(deadlines).min()
    }

    /// Runs the checks due and fails calls past their deadline.
    pub fn tick(&mut self, now: Millis) {
        if !self.alive || !self.leading {
            return;
        }
        let expired: Vec<u64> = self
            .calls
            .iter()
            .filter(|(_, (_, at))| at.is_some_and(|at| at <= now))
            .map(|(call, _)| *call)
            .collect();
        for call in expired {
            self.answered(now, call, Err(CallFailure::TimedOut));
        }
        let due: Vec<String> = self
            .tracks
            .iter()
            .filter(|(_, t)| !t.in_flight && t.next_at <= now)
            .map(|(eph, _)| eph.clone())
            .collect();
        for eph in due {
            if let Some(track) = self.tracks.get_mut(&eph) {
                track.in_flight = true;
            }
            let check = FollowerCheckRequest {
                parent: TaskId::EMPTY,
                term: self.state.term,
                sender: self.node.clone(),
            };
            let body = encode(1 << 20, |out| check.write(out)).unwrap();
            self.send(
                FOLLOWER_CHECK,
                Purpose::Check { node: eph },
                Some(now + self.check.timeout),
                body,
            );
        }
    }

    /// Crashes: every call and track is dropped.
    pub fn crash(&mut self) {
        self.alive = false;
        self.leading = false;
        self.calls.clear();
        self.tracks.clear();
        self.waiting_joins.clear();
    }
}
