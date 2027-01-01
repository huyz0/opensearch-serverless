//! What the full leader asks of its host, done: its calls sent, its
//! answers given, its states applied, its fetches sent within their bound.

use std::sync::Arc;
use std::time::Duration;

use oss_stock_allocation::FetchAnswer;
use oss_stock_cluster_state::{Settings, WireCtx};
use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, PUBLISH_STATE, START_JOIN, VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::{FollowerCheckRequest, JoinRequest, MAX_MESSAGE_BYTES, encode};
use oss_stock_coordination::{Follower, Millis, RequestId};
use oss_stock_leader::{Bodies, CheckAnswer, LeaderEffect as Effect, SendFailure};
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

use super::super::super::TermVersion;
use super::super::super::allocation::fetch_request;
use super::super::super::leader_settings;
use super::super::{Out, Purpose, Stand};
use super::parts::{admin_exception_of, exception_of, not_cluster_manager};
use super::{FETCH_TIMEOUT, LeadCall, fetched};
use crate::profile::stock::STATE_LIMIT;
use crate::profile::stock::applier::StateApplier;

impl Stand {
    /// A shard report while no full leader leads.
    pub(in super::super) fn not_cluster_manager(&mut self, request: RequestId) {
        self.out.push_back(not_cluster_manager(request));
    }

    /// Does what the leader asks until it asks nothing, sending the
    /// fetches its rounds queued; hands the term back once it stepped
    /// down.
    pub(in super::super) fn lead_drain(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
    ) {
        let mut down = false;
        let mut abdicated = false;
        loop {
            self.send_fetches(now);
            let Some(effect) = self.lead.as_mut().and_then(|lead| lead.leader.poll()) else {
                break;
            };
            match effect {
                Effect::SteppedDown { reason } => {
                    oss_obs::info!(
                        "stock cluster-manager stands down",
                        reason = reason.as_str()
                    );
                    down = true;
                }
                Effect::Abdicated { to, term } => {
                    oss_obs::info!(
                        "stock cluster-manager handed the role on",
                        to = to.name.as_str(),
                        term = term
                    );
                    abdicated = true;
                }
                Effect::Halted { error } => {
                    self.lead = None;
                    self.clear_calls();
                    self.next_election = None;
                    follower.halt_with(error);
                    return;
                }
                Effect::Apply { version, state } => self.apply(follower, version, state, now),
                other => self.effect(other, now),
            }
        }
        if down {
            self.lead_hand_back(follower);
            if abdicated {
                self.hold(now);
            }
            return;
        }
        if let Some(lead) = self.lead.as_mut()
            && lead.recheck
            && lead.leader.is_idle()
        {
            lead.recheck = false;
            let next = lead.allocation().next_delayed(lead.leader.state(), now);
            lead.delayed_at = next;
        }
    }

    /// The leader's committed state, applied here at once; then the
    /// allocation's delays and the dynamic settings follow it.
    fn apply(
        &mut self,
        follower: &mut Follower<StateApplier>,
        version: i64,
        state: Arc<oss_stock_cluster_state::ClusterState>,
        now: Millis,
    ) {
        follower.applier_mut().install(Arc::clone(&state));
        self.out.push_back(Out::Apply(Arc::clone(&state)));
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        let next = lead.allocation().applied(&state, now);
        lead.delayed_at = next;
        lead.settings = leader_settings::read(&Settings::default(), &state, &lead.settings);
        lead.leader.set_settings(lead.settings);
        lead.leader.applied(version, now);
    }

    fn effect(&mut self, effect: Effect<super::Asker>, now: Millis) {
        match effect {
            Effect::Validate { call, request } => self.validate(call, request, now),
            Effect::JoinAnswer { call, result } | Effect::ShardFailedAnswer { call, result } => {
                let out = match result {
                    Ok(()) => Out::Reply {
                        request: call.request,
                        result: Ok(Vec::new()),
                    },
                    Err(failure) => Out::Fail {
                        request: call.request,
                        exception: Box::new(exception_of(failure, call.shard.as_deref())),
                    },
                };
                self.out.push_back(out);
            }
            Effect::MappingAnswer { call, result } => {
                self.out
                    .push_back(super::mapping::answer(call.request, result));
            }
            Effect::AdminAnswer { call, result } => {
                let out = match result {
                    // `AcknowledgedResponse`: its one boolean.
                    Ok(acknowledged) => Out::Reply {
                        request: call.request,
                        // ALLOC: the one byte of the answer.
                        result: Ok(vec![u8::from(acknowledged)]),
                    },
                    Err(failure) => Out::Fail {
                        request: call.request,
                        exception: Box::new(admin_exception_of(failure)),
                    },
                };
                self.out.push_back(out);
            }
            Effect::Publish { to, version, form } => self.publish_lead(to, version, form, now),
            Effect::Commit {
                to,
                version,
                commit,
            } => {
                let purpose = Purpose::Lead(LeadCall::Commit {
                    to: Box::new(to.clone()),
                    version,
                });
                self.send(Some(purpose), to, COMMIT_STATE, |o| commit.write(o));
            }
            Effect::Committed {
                version,
                elapsed_ms,
            } => {
                oss_obs::debug!(
                    "stock cluster-manager committed",
                    version = version,
                    elapsed_ms = elapsed_ms
                );
                let published = self
                    .lead
                    .as_ref()
                    .and_then(|lead| lead.leader.publishing(version));
                if let Some((state, _)) = published {
                    let committed = TermVersion::of(state);
                    // ALLOC: one shared term and version per committed state.
                    self.out.push_back(Out::Committed(Arc::new(committed)));
                }
            }
            Effect::NodeAck {
                node,
                version,
                error: Some(error),
            } => oss_obs::warn!(
                "stock node did not apply a published state",
                node = node.name.as_str(),
                version = version,
                error = error.as_str()
            ),
            Effect::StartJoin { to, request } => {
                self.send(None, to, START_JOIN, |o| request.write(o));
            }
            Effect::Join { to, join } => {
                let request = JoinRequest {
                    parent: TaskId::EMPTY,
                    source: self.local.clone(),
                    minimum_term: join.term,
                    join: Some(*join),
                };
                self.send(None, to, JOIN, |o| request.write(o));
            }
            Effect::FollowerCheck {
                id,
                to,
                term,
                timeout_ms,
            } => self.follower_check(
                super::Check {
                    id,
                    to: *to,
                    term,
                    timeout_ms,
                },
                now,
            ),
            Effect::TaskFailed { source, failure } => {
                let failure = format!("{failure:?}");
                oss_obs::error!(
                    "stock cluster-manager task failed",
                    source = source.as_str(),
                    failure = &failure
                );
            }
            Effect::NodeAck { .. }
            | Effect::SteppedDown { .. }
            | Effect::Abdicated { .. }
            | Effect::Halted { .. }
            | Effect::Apply { .. } => {}
        }
    }

    fn validate(&mut self, call: super::Asker, request: Box<JoinRequest>, now: Millis) {
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        let body = WireCtx::new(WireVersion::SHELL, &self.customs)
            .and_then(|ctx| lead.validation.body(lead.leader.state(), &ctx))
            .map_err(|e| e.to_string());
        match body {
            Ok(body) => {
                let to = request.source.clone();
                let call = self.call(Some(Purpose::Lead(LeadCall::Validate { request, call })));
                self.out.push_back(Out::Send {
                    call,
                    to: Box::new(to),
                    action: VALIDATE_COMPRESSED_JOIN,
                    body,
                    timeout: None,
                });
            }
            Err(why) => {
                // The leader answers the join with the failure.
                let _ = lead.leader.join_validated(request, call, Err(why), now);
            }
        }
    }

    fn publish_lead(
        &mut self,
        to: oss_transport::node::DiscoveryNode,
        version: i64,
        form: oss_stock_leader::Form,
        now: Millis,
    ) {
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        if lead.bodies.as_ref().is_none_or(|(at, _)| *at != version) {
            lead.bodies = Some((version, Bodies::new(STATE_LIMIT)));
        }
        let body = match (lead.leader.publishing(version), lead.bodies.as_mut()) {
            (Some((state, previous)), Some((_, bodies))) => {
                WireCtx::new(WireVersion::SHELL, &self.customs)
                    .and_then(|ctx| bodies.body(form, state, previous, &ctx))
                    .map_err(|e| e.to_string())
            }
            _ => return,
        };
        match body {
            Ok(body) => {
                let call = self.call(Some(Purpose::Lead(LeadCall::Publish {
                    to: Box::new(to.clone()),
                    version,
                })));
                self.out.push_back(Out::Send {
                    call,
                    to: Box::new(to),
                    action: PUBLISH_STATE,
                    body,
                    timeout: None,
                });
            }
            Err(why) => lead
                .leader
                .publish_failed(&to, version, SendFailure::Other(why), now),
        }
    }

    pub(in super::super) fn follower_check(&mut self, check: super::Check, now: Millis) {
        let request = FollowerCheckRequest {
            parent: TaskId::EMPTY,
            term: check.term,
            sender: self.local.clone(),
        };
        match encode(MAX_MESSAGE_BYTES, |o| request.write(o)) {
            Ok(body) => {
                let (to, timeout) = (check.to.clone(), Duration::from_millis(check.timeout_ms));
                // ALLOC: one check kept per node checked, until answered.
                let call = self.call(Some(Purpose::Lead(LeadCall::Check(Box::new(check)))));
                self.out.push_back(Out::Send {
                    call,
                    to: Box::new(to),
                    action: FOLLOWER_CHECK,
                    // ALLOC: one small message per check.
                    body: Arc::from(body),
                    timeout: Some(timeout),
                });
            }
            Err(_) => {
                if let Some(lead) = self.lead.as_mut() {
                    lead.leader
                        .follower_check_answered(check.id, CheckAnswer::Failed, now);
                }
            }
        }
    }

    /// Sends the fetches the allocation has room for, and the reroute a
    /// round asked for. A fetch for a node no longer in the state fails
    /// at once, not asked again.
    fn send_fetches(&mut self, now: Millis) {
        let Some(lead) = self.lead.as_mut() else {
            return;
        };
        if lead.retry_at.is_some() {
            // The job pool was full a moment ago: the reroute a round asked
            // for still runs, the fetches wait.
            if lead.allocation().take_reroute() {
                lead.leader
                    .reroute(super::FETCH_REROUTE, oss_stock_leader::Priority::High, now);
            }
            return;
        }
        let (fetches, reroute) = {
            let mut allocation = lead.allocation();
            let fetches = allocation.sendable();
            if !fetches.is_empty() {
                let (out, bytes, left_out) = allocation.gateway_load();
                oss_obs::debug!(
                    "stock cluster-manager gateway fetches",
                    sending = fetches.len(),
                    out = out,
                    answer_bytes = bytes,
                    nodes_left_out = left_out
                );
            }
            (fetches, allocation.take_reroute())
        };
        if reroute {
            lead.leader
                .reroute(super::FETCH_REROUTE, oss_stock_leader::Priority::High, now);
        }
        for fetch in fetches {
            let Some(lead) = self.lead.as_mut() else {
                return;
            };
            let to = lead.leader.state().nodes.nodes.get(&fetch.node).cloned();
            let (action, request) = fetch_request(&fetch);
            let body = to.as_ref().and_then(|_| {
                // ALLOC: one request per fetch, bounded by the state limit.
                let mut body = Vec::new();
                request
                    .write(&mut Output::new(&mut body, STATE_LIMIT))
                    .ok()
                    .map(|()| body)
            });
            match (to, body) {
                (Some(to), Some(body)) => {
                    let call = self.call(Some(Purpose::Lead(LeadCall::Fetch(Box::new(fetch)))));
                    self.out.push_back(Out::Send {
                        call,
                        to: Box::new(to),
                        action,
                        body: Arc::from(body),
                        timeout: Some(FETCH_TIMEOUT),
                    });
                }
                _ => fetched(lead, &fetch, FetchAnswer::Failed { retryable: false }, now),
            }
        }
    }
}
