//! The full leader in the standing machine (ADR 0227).
//!
//! A caretaker that won, committed its elected state and found no Java
//! node to hand the role to hands its coordination state over to a
//! [`Leader`] instead of staying the manager of what it published. From
//! then on the leader answers pre-votes, joins, leader checks, peers
//! requests and the shard reports, runs the followers checks and
//! publishes the states its tasks make; one [`Allocation`] serves the
//! leadership. When the leader steps down (abdicating to a Java node
//! that joined, a later term, a failed apply) the coordination state goes
//! back to the follower, as the caretaker's does.
//!
//! The host's part, beyond sending and answering:
//!
//! - the leader's committed states are applied inline, then
//!   [`Allocation::applied`] and the leader's own `applied`, in that order;
//! - the gateway fetches the rounds ask for go out with a deadline, and
//!   an answer that asks for it reroutes at `HIGH`
//!   (`async_shard_batch_fetch`);
//! - delayed copies reroute at `NORMAL` (`assign delayed unassigned
//!   shards`) once their delay ends, timed again after each applied state
//!   and after a delayed reroute once the leader is idle, as Java's
//!   `DelayedAllocationService` does after a round that changed nothing.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_stock_allocation::{Fetch, FetchAnswer, Lcg};
use oss_stock_cluster_state::Settings;
use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS,
    REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::wire::{
    JoinRequest, LeaderCheckRequest, MAX_MESSAGE_BYTES, PreVoteRequest, PublishWithJoinResponse,
    Rejection, decode, encode,
};
use oss_stock_coordination::{CallFailure, Follower, Millis, RequestId};
use oss_stock_leader::{
    Bodies, CheckAnswer, CheckId, Leader, LeaderSettings, Limits, Priority, SendFailure,
    ValidationBody,
};
use oss_stock_manager::{DefaultElectionStrategy, DiskPersistedState};
use oss_stock_wire::cluster_shard::actions::{FAILURE, STARTED};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::node::DiscoveryNode;

use super::super::allocation::{Allocation, Bounds, Shared, Sources, answer_of};
use super::super::files::DirFiles;
use super::super::leader_settings;
use super::effects::new_uuid_source;
use super::{Out, Stand, stale, unreadable};
use crate::profile::stock::STATE_LIMIT;
use crate::profile::stock::applier::StateApplier;

#[path = "stand_lead_effects.rs"]
mod effects;
#[path = "serve_mapping.rs"]
mod mapping;
#[path = "stand_lead_parts.rs"]
mod parts;
use parts::{Held, UuidIds, failure_text, give_back, read_entry, send_failure};
pub(super) use parts::{is_shard_report, wall_ms};

type Led = Leader<DiskPersistedState<DirFiles>, DefaultElectionStrategy, Asker>;

/// The leader's bounds: Java bounds neither, but a queue with no bound
/// holds any number of requests.
const LIMITS: Limits = Limits {
    queued_tasks: 10_000,
    lag_checks: 16,
};
/// The allocation's bounds: gateway answers kept, fetches out at once.
const BOUNDS: Bounds = Bounds {
    answer_bytes: 64 * 1024 * 1024,
    fetches: 16,
};
/// How long a gateway fetch may take. Java's has no time-out; here a
/// fetch must come back to free its slot (see [`Allocation`]).
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// The most states the leader holds room for at once: the one applied
/// and the one being published, with one to spare.
const HELD_STATES: usize = 3;
/// How long a call the node had no room to send waits before it is sent
/// again: a full job pool frees as calls end.
const UNSENT_RETRY_MS: Millis = 1_000;
/// The reason of a reroute a gateway answer asks for.
const FETCH_REROUTE: &str = "async_shard_batch_fetch";
/// The reason of the reroute of delayed copies.
const DELAYED_REROUTE: &str = "assign delayed unassigned shards";

/// The request a leader's answer goes to, with the shard a shard-failed
/// request names, which its `NoLongerPrimaryShardException` carries.
#[derive(Debug)]
pub(crate) struct Asker {
    pub(super) request: RequestId,
    pub(super) shard: Option<Box<ShardId>>,
}

/// What a call of the leader was for.
pub(crate) enum LeadCall {
    Publish {
        to: Box<DiscoveryNode>,
        version: i64,
    },
    Commit {
        to: Box<DiscoveryNode>,
        version: i64,
    },
    Validate {
        request: Box<JoinRequest>,
        call: Asker,
    },
    Check(Box<Check>),
    Fetch(Box<Fetch>),
}

/// A follower check, kept to be sent again when it never left.
pub(crate) struct Check {
    pub(super) id: CheckId,
    pub(super) to: DiscoveryNode,
    pub(super) term: i64,
    pub(super) timeout_ms: u64,
}

/// One leadership.
pub(super) struct Lead {
    pub(super) leader: Led,
    pub(super) allocation: Arc<Mutex<Allocation>>,
    /// The publication bodies of one version.
    bodies: Option<(i64, Bodies)>,
    validation: ValidationBody,
    settings: LeaderSettings,
    /// When delayed copies are next due.
    pub(super) delayed_at: Option<Millis>,
    /// A delayed reroute ran: time the next once the leader is idle.
    pub(super) recheck: bool,
    /// When calls that never left are sent again; no fetch goes out
    /// before then.
    pub(super) retry_at: Option<Millis>,
    /// Follower checks that never left, sent again at `retry_at`: one per
    /// node at most, as each node has one check out.
    unsent_checks: Vec<Check>,
}

impl Lead {
    pub(super) fn term(&self) -> i64 {
        self.leader.coordination().current_term()
    }

    fn allocation(&self) -> std::sync::MutexGuard<'_, Allocation> {
        self.allocation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Stand {
    /// Whether the full leader leads.
    pub(super) fn leads(&self) -> bool {
        self.lead
            .as_ref()
            .is_some_and(|lead| lead.leader.is_leading())
    }

    /// How an action no handler serves is answered now.
    pub(crate) fn unserved(&mut self, follower: &Follower<StateApplier>) -> super::super::Unserved {
        use super::super::Unserved;
        let handing_on = self.handing_on(follower);
        if self.leads() && follower.halted().is_none() {
            Unserved::Leading
        } else if handing_on {
            Unserved::HandingOn
        } else {
            Unserved::NotFound
        }
    }

    pub(super) fn lead_wake(&self) -> Option<Millis> {
        let lead = self.lead.as_ref()?;
        [lead.leader.next_wake_ms(), lead.delayed_at, lead.retry_at]
            .into_iter()
            .flatten()
            .min()
    }

    /// Hands the caretaker's state to a full leader once it can: it leads
    /// a committed state with nothing of its own or the host's in flight.
    pub(super) fn take_lead(&mut self, follower: &mut Follower<StateApplier>, now: Millis) {
        if self.publish_deadline.is_some()
            || !matches!(
                self.keeper.as_ref().map(super::Keeper::mode),
                Some(super::Standing::Leader)
            )
        {
            return;
        }
        let Some(keeper) = self.keeper.take_if(|keeper| keeper.can_hand_over()) else {
            // It leads its committed state with nothing out, yet cannot
            // hand over: it saw a later term. The follower takes the term
            // back and stands again above it, as the Java's leader does
            // (`updateMaxTermSeen`).
            self.hand_back(follower);
            return;
        };
        let handover = match keeper.hand_over() {
            Ok(handover) => handover,
            Err(keeper) => {
                self.keeper = Some(*keeper);
                return;
            }
        };
        let state = handover.coordination.last_accepted();
        let settings =
            leader_settings::read(&Settings::default(), state, &LeaderSettings::default());
        let new_id = new_uuid_source();
        let sources = Sources {
            ids: Box::new(UuidIds(Box::new(new_id))),
            batch_ids: Box::new(UuidIds(Box::new(new_uuid_source()))),
            random: Box::new(Lcg::new((self.random)())),
            wall_ms: Box::new(wall_ms),
        };
        let allocation = Allocation::new(Settings::default(), BOUNDS, sources, state, now);
        let delayed_at = allocation.next_delayed(state, now);
        let allocation = Arc::new(Mutex::new(allocation));
        let leader = Leader::new(
            handover,
            self.local.clone(),
            LIMITS,
            settings,
            Box::new(Held::default()),
            Box::new(Shared(Arc::clone(&allocation))),
            Box::new(new_uuid_source()),
        );
        match leader {
            Ok(leader) => {
                oss_obs::info!(
                    "stock cluster-manager leads",
                    term = leader.coordination().current_term()
                );
                self.next_election = None;
                // Unknown actions are handed on from its step down until
                // it applied another manager's state.
                self.led = Some(leader.coordination().current_term());
                self.lead = Some(Box::new(Lead {
                    leader,
                    allocation,
                    bodies: None,
                    validation: ValidationBody::new(STATE_LIMIT),
                    settings,
                    delayed_at,
                    recheck: false,
                    retry_at: None,
                    unsent_checks: Vec::new(),
                }));
                self.lead_drain(follower, now);
            }
            Err(handover) => {
                oss_obs::warn!("stock cluster-manager could not lead what it handed over");
                let persisted = handover.coordination.into_persisted();
                give_back(follower, persisted, handover.last_join);
            }
        }
    }

    /// A request while the full leader holds the term; `false` when the
    /// follower answers it.
    pub(super) fn lead_request(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        (request, action): (RequestId, &str),
        body: &[u8],
    ) -> bool {
        let Some(lead) = self.lead.as_mut() else {
            return false;
        };
        let answer = match action {
            REQUEST_PRE_VOTE => match decode(body, "a pre-vote request", PreVoteRequest::read) {
                Ok(asked) => lead.leader.pre_vote_request(&asked).and_then(|response| {
                    // ALLOC: a pre-vote answer, three longs.
                    encode(MAX_MESSAGE_BYTES, |o| response.write(o)).map_err(|e| unreadable(&e))
                }),
                Err(e) => Err(unreadable(&e)),
            },
            JOIN => match decode(body, "a join request", JoinRequest::read) {
                Ok(joining) => {
                    let asker = Asker {
                        request,
                        shard: None,
                    };
                    let taken = lead.leader.join_request(joining, asker, now).is_ok();
                    self.lead_drain(follower, now);
                    if taken {
                        return true;
                    }
                    if self.lead.is_none() {
                        // Stepped down: the follower answers it.
                        return false;
                    }
                    Err(Rejection::coordination(
                        "this node no longer leads".to_owned(),
                    ))
                }
                Err(e) => Err(unreadable(&e)),
            },
            LEADER_CHECK => match decode(body, "a leader check", LeaderCheckRequest::read) {
                Ok(check) => lead.leader.leader_check(&check.sender).map(|()| Vec::new()),
                Err(e) => Err(unreadable(&e)),
            },
            REQUEST_PEERS => self.peers_answer(),
            START_JOIN | PUBLISH_STATE | COMMIT_STATE | FOLLOWER_CHECK => {
                match stale(action, body, lead.term()) {
                    Some(refused) => Err(refused),
                    None => {
                        // ALLOC: one reason per stepping down.
                        lead.leader
                            .step_down(&format!("a [{action}] of a later term"));
                        self.lead_drain(follower, now);
                        return false;
                    }
                }
            }
            STARTED => match read_entry(body, "a started shard entry", StartedShardEntry::read) {
                Ok(entry) => {
                    // Answered at once, as the Java's handler does.
                    self.out.push_back(Out::Reply {
                        request,
                        result: Ok(Vec::new()),
                    });
                    lead.leader.shard_started(entry, now);
                    self.lead_drain(follower, now);
                    return true;
                }
                Err(refused) => Err(refused),
            },
            FAILURE => match read_entry(body, "a failed shard entry", FailedShardEntry::read) {
                Ok(entry) => {
                    let asker = Asker {
                        request,
                        // ALLOC: the shard, once per failed-shard request.
                        shard: Some(Box::new(entry.shard.clone())),
                    };
                    lead.leader.shard_failed(entry, asker, now);
                    self.lead_drain(follower, now);
                    return true;
                }
                Err(refused) => Err(refused),
            },
            _ => return false,
        };
        self.out.push_back(Out::Reply {
            request,
            result: answer,
        });
        self.lead_drain(follower, now);
        true
    }

    /// The answer to a call of the leader.
    pub(super) fn lead_answered(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        call: LeadCall,
        (result, remote, unsent): (Result<&[u8], CallFailure>, Option<&RemoteException>, bool),
    ) {
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        match call {
            // A check or fetch the node had no room to send is no answer:
            // it goes again a moment later, and counts toward nothing.
            LeadCall::Check(check) if unsent => {
                lead.unsent_checks.push(*check);
                lead.retry_at
                    .get_or_insert(now.saturating_add(UNSENT_RETRY_MS));
            }
            LeadCall::Fetch(fetch) if unsent => {
                lead.allocation().unsent(*fetch);
                lead.retry_at
                    .get_or_insert(now.saturating_add(UNSENT_RETRY_MS));
            }
            LeadCall::Publish { to, version } => {
                match result.map_err(send_failure).and_then(|body| {
                    decode(body, "a publish answer", PublishWithJoinResponse::read)
                        .map_err(|e| SendFailure::Other(e.to_string()))
                }) {
                    Ok(answer) => lead.leader.publish_response(&to, version, answer, now),
                    Err(failure) => lead.leader.publish_failed(&to, version, failure, now),
                }
            }
            LeadCall::Commit { to, version } => {
                let result = result.map(|_| ()).map_err(|f| failure_text(&f));
                lead.leader.commit_response(&to, version, result, now);
            }
            LeadCall::Validate { request, call } => {
                let answer = result.map(|_| ()).map_err(|f| failure_text(&f));
                if let Err((_, call)) = lead.leader.join_validated(request, call, answer, now) {
                    self.out.push_back(Out::Reply {
                        request: call.request,
                        result: Err(Rejection::coordination(
                            "this node no longer leads".to_owned(),
                        )),
                    });
                }
            }
            LeadCall::Check(check) => {
                let id = check.id;
                let answer = match result {
                    Ok(_) => CheckAnswer::Ok,
                    Err(CallFailure::Disconnected) => CheckAnswer::Unreachable,
                    Err(CallFailure::Unhealthy) => CheckAnswer::Unhealthy,
                    Err(_) => CheckAnswer::Failed,
                };
                lead.leader.follower_check_answered(id, answer, now);
            }
            LeadCall::Fetch(fetch) => {
                let answer = match (result, remote) {
                    (Ok(body), _) => answer_of(&fetch, Ok(body)),
                    (Err(_), Some(cause)) => answer_of(&fetch, Err(cause)),
                    // `ReceiveTimeoutTransportException`, or no room to send.
                    (Err(CallFailure::TimedOut), None) => FetchAnswer::Failed { retryable: true },
                    (Err(_), None) => FetchAnswer::Failed { retryable: false },
                };
                fetched(lead, &fetch, answer, now);
            }
        }
        self.lead_drain(follower, now);
    }

    /// The connection to `node` is gone.
    pub(crate) fn disconnected(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        node: &DiscoveryNode,
    ) {
        if let Some(lead) = self.lead.as_mut() {
            lead.leader.disconnected(node, now);
            self.lead_drain(follower, now);
        }
    }

    /// The time moved: the leader's timers, then delayed copies due.
    pub(super) fn lead_tick(&mut self, follower: &mut Follower<StateApplier>, now: Millis) {
        self.next_election = None;
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        lead.leader.wake(now);
        if lead.retry_at.is_some_and(|at| at <= now) {
            lead.retry_at = None;
            for check in std::mem::take(&mut lead.unsent_checks) {
                self.follower_check(check, now);
            }
        }
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        if lead.delayed_at.is_some_and(|at| at <= now) {
            lead.delayed_at = None;
            lead.recheck = true;
            lead.leader.reroute(DELAYED_REROUTE, Priority::Normal, now);
        }
        self.lead_drain(follower, now);
    }

    /// The leader stepped down: the follower takes the term back.
    pub(super) fn lead_hand_back(&mut self, follower: &mut Follower<StateApplier>) {
        let Some(lead) = self.lead.take() else {
            return;
        };
        self.clear_calls();
        if let Some(back) = lead.leader.into_handback() {
            let term = back.coordination.current_term();
            give_back(follower, back.coordination.into_persisted(), back.last_join);
            oss_obs::info!("stock cluster-manager stepped down", term = term);
        }
    }
}

/// A fetch came back: a reroute when the answer asks for one.
fn fetched(lead: &mut Lead, fetch: &Fetch, answer: FetchAnswer, now: Millis) {
    // The lock is let go before the leader runs a round, which takes it.
    let again = lead.allocation().answered(fetch, answer);
    if again {
        lead.leader.reroute(FETCH_REROUTE, Priority::High, now);
    }
}
