//! The group as a client sees it ([ADR 0904] T5): it finds the leader,
//! follows hints, retries only what a definite answer says was not
//! proposed, and returns at once, with no retry, when a write may have been.
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_state::store::{Exchange, GroupStore};
use oss_state::wire::{Request, decode_reply, encode_request};
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::{CALL_ACTION, StateFrame};

use super::link::{LinkError, Peer, body_of};
use super::roster::Roster;

/// How a client waits and retries.
#[derive(Clone, Debug)]
pub struct ClientSettings {
    /// One call, from first attempt to the end, at most.
    pub deadline: Duration,
    /// One attempt, at most.
    pub attempt: Duration,
    /// Members tried at most, in all, for one call.
    pub max_hops: usize,
    /// The first pause after a `Busy` or `NotLeader`; it doubles up to
    /// 32 times this.
    pub backoff: Duration,
    /// After a call that ran out its deadline, calls fail at once for this
    /// long, so a down group does not hold every caller for the deadline
    /// (zero: never).
    pub cooldown: Duration,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(5),
            attempt: Duration::from_secs(2),
            max_hops: 12,
            backoff: Duration::from_millis(20),
            cooldown: Duration::from_secs(1),
        }
    }
}

/// A client of one group, as the register seam.
pub struct GroupClient;

impl GroupClient {
    /// The group `group` with `members` (`(voter id, node id)`), reached
    /// through `peer`.
    pub fn open(
        group: u64,
        members: Vec<(NodeId, String)>,
        peer: Arc<dyn Peer>,
        settings: ClientSettings,
    ) -> GroupStore<Group> {
        GroupStore::new(Group {
            group,
            members,
            roster: None,
            peer,
            settings,
            leader: AtomicUsize::new(0),
            down_until: Mutex::new(None),
        })
    }
}

/// The exchange behind [`GroupClient::open`].
pub struct Group {
    group: u64,
    members: Vec<(NodeId, String)>,
    // The members the group itself names, when this client learns them.
    roster: Option<Arc<Roster>>,
    peer: Arc<dyn Peer>,
    settings: ClientSettings,
    // The member that answered last, so a steady state is one hop.
    leader: AtomicUsize,
    // Until when calls fail at once, after one ran out its deadline.
    down_until: Mutex<Option<Instant>>,
}

impl Group {
    /// A client of `group` reaching `members` through `peer`.
    #[must_use]
    pub fn new(
        group: u64,
        members: Vec<(NodeId, String)>,
        peer: Arc<dyn Peer>,
        settings: ClientSettings,
    ) -> Self {
        Self {
            group,
            members,
            roster: None,
            peer,
            settings,
            leader: AtomicUsize::new(0),
            down_until: Mutex::new(None),
        }
    }

    /// A client of `group` asking the members `roster` holds now.
    #[must_use]
    pub fn learning(
        group: u64,
        roster: Arc<Roster>,
        peer: Arc<dyn Peer>,
        settings: ClientSettings,
    ) -> Self {
        Self {
            roster: Some(roster),
            ..Self::new(group, Vec::new(), peer, settings)
        }
    }

    fn members_now(&self) -> Vec<(NodeId, String)> {
        self.roster
            .as_ref()
            .map_or_else(|| self.members.clone(), |r| r.members())
    }

    // Reads the group's configuration again, within the call's deadline;
    // true when the list changed hands.
    fn learn(&self, deadline: Instant) -> bool {
        self.roster
            .as_ref()
            .is_some_and(|r| r.refresh(self.peer.as_ref(), self.settings.attempt, deadline))
    }

    fn pause(&self, hop: usize, deadline: Instant) {
        let shift = u32::try_from(hop.min(5)).unwrap_or(5);
        let base = self
            .settings
            .backoff
            .saturating_mul(1u32.wrapping_shl(shift));
        // Up to half again, so callers do not move in step.
        let jitter = oss_blob::register::initial_generation().map_or(0, |r| r % 512);
        let extra = base
            .saturating_mul(u32::try_from(jitter).unwrap_or(0))
            .checked_div(1_024)
            .unwrap_or_default();
        let pause = base
            .saturating_add(extra)
            .min(deadline.saturating_duration_since(Instant::now()));
        thread::sleep(pause);
    }
}

impl Group {
    fn call(&self, request: &Request) -> Option<Reply> {
        let write = matches!(request, Request::Op(_));
        // A held watch may take its hold on top of an ordinary call.
        let hold = match request {
            Request::Query(oss_state::Query::Watch { hold_ms, .. }) => {
                Duration::from_millis((*hold_ms).min(oss_state::MAX_WATCH_HOLD_MS))
            }
            _ => Duration::ZERO,
        };
        let deadline = Instant::now().checked_add(self.settings.deadline.saturating_add(hold))?;
        // ALLOC: one request body.
        let mut body = Vec::new();
        encode_request(request, &mut body);
        let frame = StateFrame {
            group: self.group,
            body,
            ..StateFrame::default()
        };
        let mut members = self.members_now();
        let mut count = members.len();
        // Members that could not be reached or answered since the list last changed.
        let mut failed = 0_usize;
        let mut at = self
            .leader
            .load(Ordering::Relaxed)
            .checked_rem(count)
            .unwrap_or(0);
        for hop in 0..self.settings.max_hops {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || count == 0 {
                break;
            }
            let (_, node) = members.get(at)?;
            let attempt = left.min(self.settings.attempt.saturating_add(hold));
            let next = at.saturating_add(1).checked_rem(count).unwrap_or(0);
            match self.peer.call(node, CALL_ACTION, &frame, attempt) {
                Ok(answer) => match body_of(&answer).and_then(|b| decode_reply(&b)) {
                    Some(Reply::NotLeader(hint)) => {
                        // A leader this client does not know: the group has
                        // members it has not heard of.
                        if hint.is_some_and(|h| !members.iter().any(|(id, _)| *id == h))
                            && self.learn(deadline)
                        {
                            let here = members.get(at).map(|(id, _)| *id);
                            members = self.members_now();
                            count = members.len();
                            // The order changed: `at` names this member again.
                            at = here
                                .and_then(|h| members.iter().position(|(id, _)| *id == h))
                                .unwrap_or(0);
                            failed = 0;
                        }
                        let next = at.saturating_add(1).checked_rem(count).unwrap_or(0);
                        at = hint
                            .and_then(|h| members.iter().position(|(id, _)| *id == h))
                            .filter(|p| *p != at)
                            .unwrap_or_else(|| next.checked_rem(count).unwrap_or(0));
                        self.pause(hop, deadline);
                    }
                    Some(Reply::Busy) => {
                        // Nothing was proposed; ask again, and ask the next
                        // member if this one stays busy.
                        if hop % 2 == 1 {
                            at = next;
                        }
                        self.pause(hop, deadline);
                    }
                    Some(reply) => {
                        self.leader.store(at, Ordering::Relaxed);
                        return Some(reply);
                    }
                    // Answered, but unreadable: a write may have applied.
                    None if write => return Some(Reply::Ambiguous),
                    None => at = next,
                },
                // Nothing was sent: the next member.
                Err(LinkError::Busy | LinkError::Unreachable) => {
                    failed = failed.saturating_add(1);
                    at = self.after_failures(
                        &mut members,
                        &mut count,
                        &mut failed,
                        at,
                        next,
                        deadline,
                    );
                    self.pause(hop, deadline);
                }
                // Sent and not answered: a write may have applied, so it is
                // never sent again; a query is safe to ask elsewhere.
                Err(LinkError::Lost) => {
                    if write {
                        return Some(Reply::Ambiguous);
                    }
                    failed = failed.saturating_add(1);
                    at = self.after_failures(
                        &mut members,
                        &mut count,
                        &mut failed,
                        at,
                        next,
                        deadline,
                    );
                }
            }
        }
        None
    }

    // After a failure: once every member of the list failed, the list may be
    // the problem, so read it again; returns the position to ask next.
    fn after_failures(
        &self,
        members: &mut Vec<(NodeId, String)>,
        count: &mut usize,
        failed: &mut usize,
        at: usize,
        next: usize,
        deadline: Instant,
    ) -> usize {
        if *failed < *count || !self.learn(deadline) {
            return next;
        }
        *failed = 0;
        let was = members.get(at).map(|(id, _)| *id);
        *members = self.members_now();
        *count = members.len();
        // The first member after the one that failed, in the new order.
        was.and_then(|w| members.iter().position(|(id, _)| *id == w))
            .map_or(0, |p| p.saturating_add(1).checked_rem(*count).unwrap_or(0))
    }
}

impl Exchange for Group {
    fn exchange(&self, request: &Request) -> Option<Reply> {
        let down = *self
            .down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if down.is_some_and(|until| Instant::now() < until) {
            return None;
        }
        let answer = self.call(request);
        if answer.is_none() && !self.settings.cooldown.is_zero() {
            *self
                .down_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                Instant::now().checked_add(self.settings.cooldown);
        }
        answer
    }

    fn draw(&self) -> Option<u64> {
        oss_blob::register::initial_generation().ok()
    }
}
