//! What the caretaker answers while it leads, beyond leader checks.
//!
//! A join is refused, unless it stays the manager of a state it could
//! hand to no one and the joiner is a Java cluster-manager-eligible node.
//! That join is validated as the Java's `JoinHelper` validates one, by
//! sending the joiner the state to check (its cluster UUID among the
//! rest); once the joiner answers, the caretaker publishes the state with
//! it in and answers the join, and on the commit hands it the role. The
//! Java answers a join once its state is applied instead; a joiner whose
//! publication fails here finds its leader check failing and joins again.
//! A join whose validation is still out when the role moves is refused. A
//! peers request gets this node as the manager, so a Java node that comes
//! back finds it. A term-moving request older than the term it holds is
//! refused in the Java's words.

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, START_JOIN, VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, JoinRequest, MAX_MESSAGE_BYTES, PeersResponse,
    Rejection, RejectionKind, StartJoinRequest, decode, encode,
};
use oss_stock_coordination::{CallFailure, Follower, Millis, RequestId};
use oss_stock_manager::CoordinationError;
use oss_stock_manager::abdication::is_rust_manager;
use oss_transport::node::DiscoveryNode;

use super::{Out, Purpose, Stand, unreadable};
use crate::profile::stock::applier::StateApplier;

impl Stand {
    /// A join request while the caretaker leads: answered now when
    /// refused, else once its validation is answered.
    pub(super) fn join_while_leading(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        request: RequestId,
        body: &[u8],
    ) {
        let Some(keeper) = self.keeper.as_mut() else {
            return;
        };
        let joining = match decode(body, "a join request", JoinRequest::read) {
            Ok(joining) => joining,
            Err(e) => {
                self.reply(request, Err(unreadable(&e)));
                return;
            }
        };
        if !keeper.admits(&joining.source) {
            self.reply(
                request,
                Err(Rejection::coordination(
                    // ALLOC: one message per refused join.
                    "this node takes a joiner only once it found no Java node to hand the \
                     cluster-manager role to, and only a Java cluster-manager-eligible one"
                        .to_owned(),
                )),
            );
            return;
        }
        if let Some(join) = joining.join.as_ref() {
            // `handleJoinIgnoringExceptions`: a refused vote is no refused join.
            match keeper.join(join) {
                Ok(()) | Err(CoordinationError::Rejected(_)) => {}
                Err(persist) => {
                    self.reply(request, Err(illegal_state(persist.to_string())));
                    self.failed(follower, &persist);
                    return;
                }
            }
        }
        let state = keeper.coordination().last_accepted().clone();
        match self.state_body(&state, false) {
            Ok(body) => {
                let joiner = joining.source;
                let call = self.call(Some(Purpose::Validate {
                    request,
                    joiner: Box::new(joiner.clone()),
                }));
                self.out.push_back(Out::Send {
                    call,
                    to: Box::new(joiner),
                    action: VALIDATE_COMPRESSED_JOIN,
                    body,
                });
            }
            Err(why) => self.reply(request, Err(illegal_state(why))),
        }
        self.drain(follower, now);
    }

    /// The joiner answered the validation: taken in, or the join refused
    /// with its answer.
    pub(super) fn validated(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        (request, joiner): (RequestId, &DiscoveryNode),
        answer: Result<(), CallFailure>,
    ) {
        if let Err(failure) = answer {
            let refused = match failure {
                CallFailure::Remote(rejection) => rejection,
                other => illegal_state(format!("join validation failed: {other:?}")),
            };
            self.reply(request, Err(refused));
            return;
        }
        let Some(keeper) = self.keeper.as_mut() else {
            self.reply(
                request,
                Err(Rejection::coordination(
                    "this node no longer leads".to_owned(),
                )),
            );
            return;
        };
        match keeper.admit(joiner) {
            Ok(true) => {
                oss_obs::info!(
                    "stock cluster-manager took a Java node in to hand it the role",
                    node = joiner.name.as_str()
                );
                self.reply(request, Ok(Vec::new()));
            }
            Ok(false) => self.reply(
                request,
                Err(Rejection::coordination(
                    "this node takes no joiner now".to_owned(),
                )),
            ),
            Err(CoordinationError::Rejected(rejection)) => self.reply(request, Err(rejection)),
            Err(persist) => {
                self.reply(request, Err(illegal_state(persist.to_string())));
                self.failed(follower, &persist);
                return;
            }
        }
        self.drain(follower, now);
    }

    /// A peers request while it leads: its `PeerFinder` is inactive and
    /// names it, so a Java node that comes back finds the manager to join.
    pub(super) fn peers_answer(&self) -> Result<Vec<u8>, Rejection> {
        let response = PeersResponse {
            cluster_manager: Some(self.local.clone()),
            known_peers: Vec::new(),
            term: self.term(),
        };
        // ALLOC: one small answer per peers request.
        encode(MAX_MESSAGE_BYTES, |o| response.write(o)).map_err(|e| unreadable(&e))
    }

    /// Whether the follower voted for a Java node in a term not seen
    /// yet.
    pub(super) fn voted_for_java(&mut self, follower: &Follower<StateApplier>) -> bool {
        let Some(vote) = follower.last_vote() else {
            return false;
        };
        if vote.term <= self.voted_java || is_rust_manager(&vote.target) {
            return false;
        }
        self.voted_java = vote.term;
        true
    }

    /// Forgets every call in flight, refusing the joins whose validation
    /// is among them: a Java joiner waits on its join with no timeout.
    pub(super) fn clear_calls(&mut self) {
        for (_, purpose) in self.calls.drain() {
            if let Purpose::Validate { request, .. } = purpose {
                self.out.push_back(Out::Reply {
                    request,
                    result: Err(Rejection::coordination(
                        // ALLOC: one message per refused join.
                        "this node no longer leads".to_owned(),
                    )),
                });
            }
        }
    }

    fn reply(&mut self, request: RequestId, result: Result<Vec<u8>, Rejection>) {
        self.out.push_back(Out::Reply { request, result });
    }
}

fn illegal_state(message: String) -> Rejection {
    Rejection {
        kind: RejectionKind::IllegalState,
        message,
    }
}

/// The refusal of a term-moving request older than `current`, in the
/// Java's words, or `None` for one the follower answers. A publication is
/// always the follower's: its term is inside the compressed state.
pub(super) fn stale(action: &str, body: &[u8], current: i64) -> Option<Rejection> {
    let message = match action {
        START_JOIN => {
            let term = decode(body, "a start-join", StartJoinRequest::read)
                .ok()?
                .term;
            (term <= current)
                .then(|| format!("incoming term {term} not greater than current term {current}"))
        }
        COMMIT_STATE => {
            let term = decode(body, "a commit", ApplyCommitRequest::read)
                .ok()?
                .term;
            (term < current)
                .then(|| format!("incoming term {term} does not match current term {current}"))
        }
        FOLLOWER_CHECK => {
            let term = decode(body, "a follower check", FollowerCheckRequest::read)
                .ok()?
                .term;
            (term < current).then(|| {
                format!(
                    "onFollowerCheckRequest: current term is {current} but follower check request has term {term}"
                )
            })
        }
        _ => None,
    }?;
    Some(Rejection {
        kind: RejectionKind::CoordinationState,
        // ALLOC: one message per refused request.
        message,
    })
}
