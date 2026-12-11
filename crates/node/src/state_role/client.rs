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
            peer,
            settings,
            leader: AtomicUsize::new(0),
            down_until: Mutex::new(None),
        }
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
        let deadline = Instant::now().checked_add(self.settings.deadline)?;
        // ALLOC: one request body.
        let mut body = Vec::new();
        encode_request(request, &mut body);
        let frame = StateFrame {
            group: self.group,
            body,
            ..StateFrame::default()
        };
        let count = self.members.len();
        let mut at = self
            .leader
            .load(Ordering::Relaxed)
            .checked_rem(count)
            .unwrap_or(0);
        for hop in 0..self.settings.max_hops {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || count == 0 {
                return None;
            }
            let (_, node) = self.members.get(at)?;
            let attempt = left.min(self.settings.attempt);
            let next = at.saturating_add(1).checked_rem(count).unwrap_or(0);
            match self.peer.call(node, CALL_ACTION, &frame, attempt) {
                Ok(answer) => match body_of(&answer).and_then(|b| decode_reply(&b)) {
                    Some(Reply::NotLeader(hint)) => {
                        at = hint
                            .and_then(|h| self.members.iter().position(|(id, _)| *id == h))
                            .filter(|p| *p != at)
                            .unwrap_or(next);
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
                    at = next;
                    self.pause(hop, deadline);
                }
                // Sent and not answered: a write may have applied, so it is
                // never sent again; a query is safe to ask elsewhere.
                Err(LinkError::Lost) => {
                    if write {
                        return Some(Reply::Ambiguous);
                    }
                    at = next;
                }
            }
        }
        None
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
