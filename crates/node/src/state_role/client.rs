//! The group as a client sees it ([ADR 0904] T5): it finds the leader,
//! follows hints, retries only what a definite answer says was not
//! proposed, and returns at once, with no retry, when a write may have been.
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_state::store::{Exchange, GroupStore};
use oss_state::wire::{Request, decode_reply, encode_request};
use oss_state::{NodeId, Reply};
use oss_transport::actions::state::{CALL_ACTION, StateFrame};

use super::link::{LinkError, Peer, body_of};
use super::places::Places;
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

/// `(voter id, node id)` pairs.
type Named = Vec<(NodeId, String)>;

/// No member answered yet.
const NO_LEADER: u64 = u64::MAX;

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
            places: None,
            heard: Mutex::new(Vec::new()),
            likely: Mutex::new((0, None)),
            peer,
            settings,
            leader: AtomicU64::new(NO_LEADER),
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
    // The pool, for a data group placed on it.
    places: Option<Arc<Places>>,
    // Members this group named in its own hints, asked before the rest.
    heard: Mutex<Vec<(NodeId, String)>>,
    // The pool version the likely replicas were worked out at, and them.
    likely: Mutex<(u64, Option<Named>)>,
    peer: Arc<dyn Peer>,
    settings: ClientSettings,
    // The id of the member that answered last, so a steady state is one
    // hop.
    leader: AtomicU64,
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
            places: None,
            heard: Mutex::new(Vec::new()),
            likely: Mutex::new((0, None)),
            peer,
            settings,
            leader: AtomicU64::new(NO_LEADER),
            down_until: Mutex::new(None),
        }
    }

    /// The same client also asking the nodes `places` puts the group on.
    #[must_use]
    pub fn with_places(mut self, places: Arc<Places>) -> Self {
        self.places = Some(places);
        self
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

    // Whom to ask, in order: members the group named, the pool's likely
    // replicas of it, then the roster (or the fixed list).
    fn members_now(&self, pool_by: Instant) -> Vec<(NodeId, String)> {
        // ALLOC: one list a call, at most 9 heard, r + 2 likely and the roster.
        let mut all = self
            .heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let likely = self.likely(pool_by);
        let known = self
            .roster
            .as_ref()
            .map_or_else(|| self.members.clone(), |r| r.members());
        for (id, node) in likely.into_iter().chain(known) {
            if !all.iter().any(|(i, _)| *i == id) {
                all.push((id, node));
            }
        }
        all
    }

    // The pool's likely replicas of this group, worked out again only when
    // the pool changed.
    fn likely(&self, pool_by: Instant) -> Vec<(NodeId, String)> {
        let Some(places) = &self.places else {
            return Vec::new();
        };
        let (version, pool) = places.pool_by(pool_by);
        let mut cached = self.likely.lock().unwrap_or_else(PoisonError::into_inner);
        if cached.0 != version || cached.1.is_none() {
            let list = pool
                .map(|p| Places::likely(&p, self.group))
                .unwrap_or_default();
            *cached = (version, Some(list));
        }
        cached.1.clone().unwrap_or_default()
    }

    // Reads the group's configuration and the pool again, within the
    // call's deadline; true when either changed. Members heard under an
    // older pool are forgotten.
    fn learn(&self, deadline: Instant) -> bool {
        let pool = self.places.as_ref().is_some_and(|p| p.refresh(deadline));
        if pool {
            self.heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        let roster = self
            .roster
            .as_ref()
            .is_some_and(|r| r.refresh(self.peer.as_ref(), self.settings.attempt, deadline));
        pool || roster
    }

    // Remembers a member the group named in a hint, when the pool can name
    // it (the roster's are already asked); true when the list to ask holds
    // it now.
    fn hear(&self, id: NodeId, pool_by: Instant) -> bool {
        let Some(node) = self.places.as_ref().and_then(|p| p.name_of_by(id, pool_by)) else {
            return false;
        };
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        if heard.iter().any(|(i, _)| *i == id) {
            return true;
        }
        if heard.len() >= oss_state::members::MAX_MEMBERS {
            heard.remove(0);
        }
        // ALLOC: at most MAX_MEMBERS entries.
        heard.push((id, node));
        true
    }

    fn forget(&self, id: NodeId) {
        self.heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(i, _)| *i != id);
    }
}

impl Group {
    fn call(&self, request: &Request, cap: Option<Instant>) -> Option<Reply> {
        let write = matches!(request, Request::Op(_));
        // A held watch may take its hold on top of an ordinary call.
        let hold = match request {
            Request::Query(oss_state::Query::Watch { hold_ms, .. }) => {
                Duration::from_millis((*hold_ms).min(oss_state::MAX_WATCH_HOLD_MS))
            }
            _ => Duration::ZERO,
        };
        let own = Instant::now().checked_add(self.settings.deadline.saturating_add(hold))?;
        let deadline = cap.map_or(own, |c| c.min(own));
        // The pool is read, when due, within half the call.
        let pool_by = half_left(deadline);
        // ALLOC: one request body.
        let mut body = Vec::new();
        encode_request(request, &mut body);
        let frame = StateFrame {
            group: self.group,
            body,
            ..StateFrame::default()
        };
        let mut members = self.members_now(pool_by);
        let mut count = members.len();
        // Members that could not be reached or answered since the list last changed.
        let mut failed = 0_usize;
        // Members this call could not reach, found busy or got no answer
        // from: a hint naming one is not followed (a leader that died with its lease
        // live is named by its quiet followers until they elect), though
        // the turn may still come round to it.
        // ALLOC: at most one entry a member, bounded by `max_hops`.
        let mut down: Vec<NodeId> = Vec::new();
        // Of those, the ones slow to fail (sent with no answer, or
        // unreachable only after a quarter of an attempt): passed over in
        // turn too, unless every member was.
        // ALLOC: as `down`.
        let mut silent: Vec<NodeId> = Vec::new();
        // The members told, in order, of `down` (see `told`). ALLOC: as `down`.
        let mut told: Vec<NodeId> = Vec::new();
        let cached = self.leader.load(Ordering::Relaxed);
        let mut at = members
            .iter()
            .position(|(id, _)| *id == cached)
            .unwrap_or(0);
        // Hops counted against `max_hops`: one that waited the whole capped
        // pause after `NotLeader` is bounded by the deadline instead, so a
        // group still electing is asked until the call's time runs out.
        let mut counted = 0_usize;
        let mut hop = 0_usize;
        // A member answered: no longer pause for one that cannot be reached.
        let mut heard = false;
        while counted < self.settings.max_hops {
            let mut paced = false;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || count == 0 {
                break;
            }
            if !members.iter().all(|(id, _)| silent.contains(id)) {
                for _ in 0..count {
                    match members.get(at) {
                        Some((id, _)) if silent.contains(id) => {
                            at = at.saturating_add(1).checked_rem(count).unwrap_or(0);
                        }
                        _ => break,
                    }
                }
            }
            let (id, node) = members.get(at)?;
            let attempt = left.min(self.settings.attempt.saturating_add(hold));
            let next = at.saturating_add(1).checked_rem(count).unwrap_or(0);
            let tried = Instant::now();
            // The members this call could not reach go with it: a quiet
            // follower whose leader is one of them campaigns, in order told.
            let hint = told::hint(&mut told, &down, *id);
            match self
                .peer
                .call_hinted(node, CALL_ACTION, &frame, attempt, hint)
            {
                Ok(answer) => match body_of(&answer).and_then(|b| decode_reply(&b)) {
                    Some(Reply::NotLeader(hint)) => {
                        heard = true;
                        // A leader this client does not know: the group has
                        // members it has not heard of.
                        if hint.is_some_and(|h| {
                            !members.iter().any(|(id, _)| *id == h)
                                && (self.hear(h, half_left(deadline))
                                    || self.learn(half_left(deadline)))
                        }) {
                            let here = members.get(at).map(|(id, _)| *id);
                            members = self.members_now(pool_by);
                            count = members.len();
                            // The order changed: `at` names this member again.
                            at = here
                                .and_then(|h| members.iter().position(|(id, _)| *id == h))
                                .unwrap_or(0);
                            failed = 0;
                        }
                        let next = at.saturating_add(1).checked_rem(count).unwrap_or(0);
                        at = hint
                            .filter(|h| !down.contains(h))
                            .and_then(|h| members.iter().position(|(id, _)| *id == h))
                            .filter(|p| *p != at)
                            .unwrap_or_else(|| next.checked_rem(count).unwrap_or(0));
                        paced = self.pause(hop, deadline, NOT_LEADER_PAUSE) >= NOT_LEADER_PAUSE;
                    }
                    Some(Reply::Busy) => {
                        // Nothing was proposed; ask again, and ask the next
                        // member if this one stays busy.
                        if hop % 2 == 1 {
                            at = next;
                        }
                        self.pause(hop, deadline, Duration::MAX);
                    }
                    Some(reply) => {
                        if let Some((id, _)) = members.get(at) {
                            self.leader.store(*id, Ordering::Relaxed);
                        }
                        return Some(reply);
                    }
                    // Answered, but unreadable: a write may have applied.
                    None if write => return Some(Reply::Ambiguous),
                    None => at = next,
                },
                // Nothing was sent: the next member.
                Err(e @ (LinkError::Busy | LinkError::Unreachable)) => {
                    // A heard member that cannot be reached is asked first
                    // no more.
                    // Counted once a member: a dead one asked again each
                    // turn does not make every member look failed.
                    if let Some((id, _)) = members.get(at)
                        && !down.contains(id)
                    {
                        down.push(*id);
                        failed = failed.saturating_add(1);
                    }
                    if let Some((id, _)) = members.get(at) {
                        if matches!(e, LinkError::Unreachable) {
                            self.forget(*id);
                        }
                        // Unreachable or busy only after a long wait (a host
                        // that stopped answering, or calls queued behind
                        // its socket still opening): passed over in turn
                        // as well.
                        if tried.elapsed() >= attempt.checked_div(4).unwrap_or_default()
                            && !silent.contains(id)
                        {
                            silent.push(*id);
                        }
                    }
                    at = self.after_failures(
                        &mut members,
                        &mut count,
                        &mut failed,
                        at,
                        next,
                        deadline,
                    );
                    self.pause(hop, deadline, pace::most(heard));
                }
                // Sent and not answered: a write may have applied, so it is
                // never sent again; a query is safe to ask elsewhere.
                Err(LinkError::Lost) => {
                    if write {
                        return Some(Reply::Ambiguous);
                    }
                    if let Some((id, _)) = members.get(at)
                        && !silent.contains(id)
                    {
                        silent.push(*id);
                        if !down.contains(id) {
                            down.push(*id);
                            failed = failed.saturating_add(1);
                        }
                    }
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
            hop = hop.saturating_add(1);
            if !paced {
                counted = counted.saturating_add(1);
            }
        }
        // No member answered: the pool is read again on the next call.
        if let Some(p) = &self.places {
            p.expire();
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
        if *failed < *count || !self.learn(half_left(deadline)) {
            return next;
        }
        *failed = 0;
        let was = members.get(at).map(|(id, _)| *id);
        *members = self.members_now(half_left(deadline));
        *count = members.len();
        // The first member after the one that failed, in the new order.
        was.and_then(|w| members.iter().position(|(id, _)| *id == w))
            .map_or(0, |p| p.saturating_add(1).checked_rem(*count).unwrap_or(0))
    }
}

impl Group {
    /// As [`Exchange::exchange`], ending by `cap` at the latest when given.
    pub fn exchange_by(&self, request: &Request, cap: Option<Instant>) -> Option<Reply> {
        let down = *self
            .down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if down.is_some_and(|until| Instant::now() < until) {
            return None;
        }
        // A call cut short by `cap` says nothing about the group.
        let capped = cap.is_some_and(|c| {
            Instant::now()
                .checked_add(self.settings.deadline)
                .is_none_or(|own| c < own)
        });
        let answer = self.call(request, cap);
        if answer.is_none() && !capped && !self.settings.cooldown.is_zero() {
            *self
                .down_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                Instant::now().checked_add(self.settings.cooldown);
        }
        answer
    }
}

impl Exchange for Group {
    fn exchange(&self, request: &Request) -> Option<Reply> {
        self.exchange_by(request, None)
    }

    fn draw(&self) -> Option<u64> {
        oss_blob::register::initial_generation().ok()
    }
}

mod pace;
use pace::{NOT_LEADER_PAUSE, half_left};
mod told;

#[cfg(test)]
mod tests;
