//! The requests a follower answers.

use oss_transport::stream::{Input, TaskId};

use super::{Effect, Follower, Mode, RequestId};
use crate::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS,
    REQUEST_PRE_VOTE, START_JOIN, VALIDATE_COMPRESSED_JOIN, VALIDATE_JOIN,
};
use crate::applier::Applier;
use crate::settings::Millis;
use crate::wire::{
    ApplyCommitRequest, FollowerCheckRequest, LeaderCheckRequest, PeersRequest, PreVoteRequest,
    PreVoteResponse, Publication, PublishResponse, PublishWithJoinResponse, Rejection,
    RejectionKind, StartJoinRequest, decode, node_text, read_state_payload,
};

/// The largest cluster state accepted, once inflated, unless the host
/// sets another with [`Follower::set_state_limit`]. A stock cluster of
/// thousands of indices publishes tens of megabytes.
pub const MAX_STATE_BYTES: usize = 536_870_912; // 512 MiB

impl<A: Applier> Follower<A> {
    /// A request for `action` arrived with `body`. Its answer comes back as
    /// an [`Effect::Reply`] (for a commit, after [`Follower::applied`]).
    pub fn request(&mut self, now: Millis, request: RequestId, action: &str, body: &[u8]) {
        self.now = self.now.max(now);
        if let Some(reason) = &self.halted {
            let refused = Rejection {
                kind: RejectionKind::IllegalState,
                // ALLOC: one message per refused request.
                message: format!("this node stopped coordinating: {reason}"),
            };
            self.out.reply(request, Err(refused));
            return;
        }
        if self.suspended && super::standing::MOVES_TERM.contains(&action) {
            let refused = Rejection {
                kind: RejectionKind::IllegalState,
                // ALLOC: one message per refused request.
                message: format!("[{action}] reached the follower while this node stands"),
            };
            self.out.reply(request, Err(refused));
            return;
        }
        let result = match action {
            REQUEST_PEERS => self.on_peers_request(request, body),
            START_JOIN => self.on_start_join(request, body),
            VALIDATE_COMPRESSED_JOIN => self.on_validate(request, body, true),
            VALIDATE_JOIN => self.on_validate(request, body, false),
            PUBLISH_STATE => self.on_publish(request, body),
            COMMIT_STATE => self.on_commit(request, body),
            FOLLOWER_CHECK => self.on_follower_check(request, body),
            LEADER_CHECK => self.on_leader_check(body),
            REQUEST_PRE_VOTE => self.on_pre_vote(request, body),
            // An eligible host takes joins only while it stands; one that
            // reaches the follower is refused as a Java follower refuses
            // it (`FollowerJoinAccumulator`), which the joiner logs quietly.
            JOIN => Err(Rejection::coordination(
                // ALLOC: one message per refused join.
                "join target is a follower".to_owned(),
            )),
            _ => Err(Rejection {
                kind: RejectionKind::IllegalState,
                // ALLOC: one message per refused request.
                message: format!("no handler for action [{action}]"),
            }),
        };
        if let Err(rejection) = result {
            self.out.reply(request, Err(rejection));
        }
    }

    /// The committed state of commit request `request` was applied, or
    /// failed to apply: the commit is answered.
    pub fn applied(&mut self, now: Millis, request: RequestId, result: Result<(), Rejection>) {
        self.now = self.now.max(now);
        self.out.reply(request, result.map(|()| Vec::new()));
    }

    fn on_peers_request(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let peers = decode(body, "a peers request", PeersRequest::read).map_err(unreadable)?;
        let term = self.state.current_term();
        let response = self.peers.handle_request(&peers, term, &mut self.out);
        self.out.reply_with(request, |out| response.write(out));
        Ok(())
    }

    /// The start-join handler: vote for the source in its term and join it.
    fn on_start_join(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let start =
            decode(body, "a start-join request", StartJoinRequest::read).map_err(unreadable)?;
        let join = self.join_leader_in_term(&start.source, start.term)?;
        let term = self.state.current_term();
        self.send_join(&start.source, term, Some(join));
        self.out.reply(request, Ok(Vec::new()));
        Ok(())
    }

    /// `runJoinValidators`: the node must read the whole state, and it must
    /// be of this node's cluster once that is committed.
    fn on_validate(
        &mut self,
        request: RequestId,
        body: &[u8],
        compressed: bool,
    ) -> Result<(), Rejection> {
        let state = if compressed {
            read_state_payload(body, self.max_state_bytes)
                .map_err(unreadable)?
                .1
        } else {
            let mut input = Input::new(body);
            TaskId::read(&mut input).map_err(unreadable)?;
            let state = input.rest();
            if state.len() > self.max_state_bytes {
                return Err(unreadable(oss_transport::WireError::TooLarge {
                    what: "a cluster state",
                    limit: u64::try_from(self.max_state_bytes).unwrap_or(u64::MAX),
                    actual: u64::try_from(state.len()).unwrap_or(u64::MAX),
                }));
            }
            return self.validated(request, state);
        };
        self.validated(request, &state)
    }

    fn validated(&mut self, request: RequestId, state: &[u8]) -> Result<(), Rejection> {
        let incoming = self.applier.validate(state)?;
        let accepted = self.state.accepted();
        if accepted.cluster_uuid_committed && accepted.cluster_uuid != incoming.cluster_uuid {
            return Err(Rejection::coordination(format!(
                "join validation on cluster state with a different cluster uuid {} than local cluster uuid {}, rejecting",
                incoming.cluster_uuid, accepted.cluster_uuid
            )));
        }
        self.out.reply(request, Ok(Vec::new()));
        Ok(())
    }

    /// `handleIncomingPublishRequest` then `handlePublishRequest`.
    fn on_publish(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let (_, payload) = read_state_payload(body, self.max_state_bytes).map_err(unreadable)?;
        let publication = Publication::from_payload(payload).map_err(unreadable)?;
        let incoming = self.applier.read(&publication)?;
        match self.accept_publication(&incoming) {
            Ok(response) => {
                self.applier.accept();
                self.out.reply_with(request, |out| response.write(out));
                Ok(())
            }
            Err(rejection) => {
                self.applier.discard();
                Err(rejection)
            }
        }
    }

    fn accept_publication(
        &mut self,
        incoming: &crate::applier::StateSummary,
    ) -> Result<PublishWithJoinResponse, Rejection> {
        let Some(source) = incoming.cluster_manager.clone() else {
            return Err(Rejection::coordination(format!(
                "received cluster state version {} with no cluster-manager, rejecting",
                incoming.version
            )));
        };
        if super::same_node(&source, &self.local) {
            return Err(Rejection::coordination(
                "no longer leading this publication's term".to_owned(),
            ));
        }
        self.state.check_cluster(&source.name, incoming)?;
        if incoming.term > self.state.accepted().term {
            self.applier.validate_pending()?;
        }
        self.ensure_term_at_least(&source, incoming.term)?;
        self.state.handle_publish(incoming)?;
        if let Err(failure) = self.applier.store_pending() {
            return Err(self.halt(failure));
        }
        // ALLOC: the eligible nodes of the accepted state, the cluster's managers.
        self.accepted_managers = incoming.cluster_manager_nodes.clone();
        self.become_follower(&source);
        Ok(PublishWithJoinResponse {
            publish: PublishResponse {
                term: incoming.term,
                version: incoming.version,
            },
            join: self.join_for(&source, incoming.term),
        })
    }

    /// `handleApplyCommit`: the commit is checked now and answered once the
    /// state is applied.
    fn on_commit(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let commit =
            decode(body, "a commit request", ApplyCommitRequest::read).map_err(unreadable)?;
        self.state.handle_commit(commit.term, commit.version)?;
        if let Err(failure) = self.applier.store_commit(commit.term, commit.version) {
            return Err(self.halt(failure));
        }
        self.applier.commit(commit.term, commit.version);
        self.out.push(Effect::Apply {
            request,
            term: commit.term,
            version: commit.version,
            manager_known: self.mode == Some(Mode::Follower),
        });
        Ok(())
    }

    /// `onFollowerCheckRequest`.
    fn on_follower_check(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let check =
            decode(body, "a follower check", FollowerCheckRequest::read).map_err(unreadable)?;
        self.ensure_term_at_least(&check.sender, check.term)?;
        let term = self.state.current_term();
        if term != check.term {
            return Err(Rejection::coordination(format!(
                "onFollowerCheckRequest: current term is [{term}], rejecting {}",
                describe(&check)
            )));
        }
        if self.state.accepted().term < term {
            self.become_follower(&check.sender);
        } else if self.mode == Some(Mode::Follower) || self.join_pending() {
            // Following, or rejoining: answer.
        } else {
            return Err(Rejection::coordination(format!(
                "onFollowerCheckRequest: received check from faulty cluster-manager, rejecting {}",
                describe(&check)
            )));
        }
        self.out.reply(request, Ok(Vec::new()));
        Ok(())
    }

    /// `PreVoteCollector.handlePreVoteRequest`: answers while no leader is
    /// followed, or when the asker is the leader followed. The term asked
    /// in moves nothing (`updateMaxTermSeen` matters only to a leader).
    fn on_pre_vote(&mut self, request: RequestId, body: &[u8]) -> Result<(), Rejection> {
        let asked = decode(body, "a pre-vote request", PreVoteRequest::read).map_err(unreadable)?;
        if let Some(leader) = self.leader()
            && !super::same_node(leader, &asked.source)
        {
            return Err(Rejection::coordination(format!(
                "rejecting PreVoteRequest{{sourceNode={}, currentTerm={}}} as there is already a leader",
                node_text(&asked.source),
                asked.current_term
            )));
        }
        let accepted = self.state.accepted();
        let response = PreVoteResponse {
            current_term: self.state.current_term(),
            last_accepted_term: accepted.term,
            last_accepted_version: accepted.version,
        };
        self.out.reply_with(request, |out| response.write(out));
        Ok(())
    }

    /// `handleLeaderCheck`: this node is never the manager.
    fn on_leader_check(&mut self, body: &[u8]) -> Result<(), Rejection> {
        let check = decode(body, "a leader check", LeaderCheckRequest::read).map_err(unreadable)?;
        Err(Rejection::coordination(format!(
            "rejecting leader check from [{}] sent to a node that is no longer the cluster-manager",
            check.sender.name
        )))
    }
}

fn describe(check: &FollowerCheckRequest) -> String {
    format!(
        "FollowerCheckRequest{{term={}, sender={}}}",
        check.term, check.sender.name
    )
}

fn unreadable(err: oss_transport::WireError) -> Rejection {
    Rejection {
        kind: RejectionKind::IllegalState,
        // ALLOC: one message per unreadable request.
        message: format!("failed to read the request: {err}"),
    }
}
