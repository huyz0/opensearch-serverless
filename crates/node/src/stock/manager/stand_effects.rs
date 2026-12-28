//! What the standing machine sends: the caretaker's effects as calls
//! and the state it committed, and the random sources it draws from.

use std::sync::Arc;

use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_stock_coordination::actions::{
    COMMIT_STATE, JOIN, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::wire::{
    JoinRequest, MAX_MESSAGE_BYTES, Publication, encode, write_state_payload,
};
use oss_stock_coordination::{CallId, Follower, Millis};
use oss_stock_manager::caretaker::{Effect, Mode as Standing};
use oss_stock_manager::election::ElectionScheduler;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

use super::{CALLS, Keeper, Out, PUBLISH_TIMEOUT, Purpose, Stand, millis};
use crate::profile::stock::STATE_LIMIT;
use crate::profile::stock::applier::StateApplier;

impl Stand {
    pub(super) fn drain(&mut self, follower: &mut Follower<StateApplier>, now: Millis) {
        let mut abdicated = false;
        while let Some(effect) = self.keeper.as_mut().and_then(Keeper::poll) {
            match effect {
                Effect::PreVote { to, request } => {
                    self.send(
                        Some(Purpose::PreVote(to.clone())),
                        to,
                        REQUEST_PRE_VOTE,
                        |o| request.write(o),
                    );
                }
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
                Effect::Publish { to, state } => self.publish(to, &state, now),
                Effect::Commit { to, commit } => {
                    self.publish_deadline = None;
                    for node in to {
                        self.send(None, node, COMMIT_STATE, |o| commit.write(o));
                    }
                    if let Some(keeper) = self.keeper.as_ref() {
                        // ALLOC: the committed state, once a publication.
                        let state = Arc::new(keeper.coordination().last_accepted().clone());
                        follower.applier_mut().install(Arc::clone(&state));
                        self.out.push_back(Out::Apply(state));
                    }
                }
                Effect::ConflictingJoiners(nodes) => {
                    for node in nodes {
                        oss_obs::warn!(
                            "stock cluster-manager left a conflicting joiner out",
                            node = node.name.as_str()
                        );
                    }
                }
                Effect::Abdicated { to, term } => {
                    oss_obs::info!(
                        "stock cluster-manager handed the role on",
                        to = to.name.as_str(),
                        term = term
                    );
                    abdicated = true;
                }
                Effect::NoAbdicationTarget => {
                    oss_obs::warn!(
                        "stock cluster-manager found no Java node to hand the role to; it stays the manager of what it published"
                    );
                }
            }
        }
        if matches!(
            self.keeper.as_ref().map(Keeper::mode),
            Some(Standing::Leader)
        ) {
            // A leader stands no more: the timer stops, as the Java's does.
            self.next_election = None;
        }
        if abdicated {
            self.hand_back(follower);
            self.hold(now);
        }
    }

    /// The Java target needs its own election: no stand before the
    /// longest election delay passed. A new candidacy draws its delays
    /// afresh, as the Java's does.
    pub(super) fn hold(&mut self, now: Millis) {
        self.scheduler = ElectionScheduler::new(self.times);
        let hold = self.times.max.saturating_add(self.times.duration);
        self.next_election = Some(now.saturating_add(millis(hold)));
    }

    /// `state` as a publication's payload (`publication`: led by the
    /// whole-state flag) or a join validation's (the state alone),
    /// deflated, shared by every addressee.
    pub(super) fn state_body(
        &self,
        state: &ClusterState,
        publication: bool,
    ) -> Result<Arc<[u8]>, String> {
        let ctx = WireCtx::new(WireVersion::SHELL, &self.customs).map_err(|e| e.to_string())?;
        // ALLOC: one encoded state, bounded by the state limit.
        let mut bytes = Vec::new();
        state
            .write(&mut Output::new(&mut bytes, STATE_LIMIT), &ctx)
            .map_err(|e| e.to_string())?;
        if !publication {
            return encode(STATE_LIMIT, |o| {
                write_state_payload(o, &TaskId::EMPTY, &bytes)
            })
            .map(Arc::<[u8]>::from)
            .map_err(|e| e.to_string());
        }
        // ALLOC: the flagged copy; the plain one goes before the deflated
        // one is made.
        let flagged = Publication::full(&bytes);
        drop(bytes);
        encode(STATE_LIMIT, |o| {
            write_state_payload(o, &TaskId::EMPTY, flagged.payload())
        })
        .map(Arc::<[u8]>::from)
        .map_err(|e| e.to_string())
    }

    pub(super) fn publish(&mut self, to: Vec<DiscoveryNode>, state: &ClusterState, now: Millis) {
        let body = self.state_body(state, true);
        match body {
            Ok(body) => {
                self.publish_deadline = Some(now.saturating_add(PUBLISH_TIMEOUT));
                for node in to {
                    let call = self.call(Some(Purpose::Publish(node.clone())));
                    // One publication, shared by every addressee.
                    self.out.push_back(Out::Send {
                        call,
                        to: Box::new(node),
                        action: PUBLISH_STATE,
                        body: Arc::clone(&body),
                    });
                }
            }
            Err(why) => {
                oss_obs::warn!(
                    "stock cluster-manager could not write its state",
                    why = why.as_str()
                );
                if let Some(keeper) = self.keeper.as_mut() {
                    keeper.publication_failed();
                }
            }
        }
    }

    pub(super) fn call(&mut self, purpose: Option<Purpose>) -> CallId {
        self.next_call = self.next_call.wrapping_add(1) & !CALLS;
        let id = self.next_call | CALLS;
        if let Some(purpose) = purpose {
            self.calls.insert(id, purpose);
        }
        CallId(id)
    }

    pub(super) fn send(
        &mut self,
        purpose: Option<Purpose>,
        to: DiscoveryNode,
        action: &'static str,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_transport::WireError>,
    ) {
        let Ok(body) = encode(MAX_MESSAGE_BYTES, write) else {
            return;
        };
        let call = self.call(purpose);
        self.out.push_back(Out::Send {
            call,
            to: Box::new(to),
            action,
            // ALLOC: one small message.
            body: Arc::from(body),
        });
    }
}

/// A random long for election delays, from the system's source.
pub(crate) fn random_long() -> impl FnMut() -> u64 + Send {
    use ring::rand::SecureRandom;
    let rng = ring::rand::SystemRandom::new();
    let mut fallback = 0x9E37_79B9_7F4A_7C15_u64;
    move || {
        let mut bytes = [0u8; 8];
        if rng.fill(&mut bytes).is_ok() {
            u64::from_le_bytes(bytes)
        } else {
            // No randomness: a step of a Weyl sequence still spreads the
            // delays of nodes that started together less, but runs.
            fallback = fallback.wrapping_add(0x9E37_79B9_7F4A_7C15);
            fallback
        }
    }
}

/// `UUIDs.randomBase64UUID`: 16 random bytes, URL-safe base64 unpadded.
pub(super) fn new_uuid_source() -> impl FnMut() -> String + Send {
    use base64::Engine;
    use ring::rand::SecureRandom;
    let rng = ring::rand::SystemRandom::new();
    move || {
        let mut bytes = [0u8; 16];
        if rng.fill(&mut bytes).is_err() {
            // No randomness: a state UUID only needs to differ from the
            // last one, which the time gives.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            bytes = nanos.to_le_bytes();
        }
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }
}
