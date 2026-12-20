//! The fleet view pulled from a peer instead of read from the store (ADR 0113).
//!
//! A node that read the fleet's leases a moment ago holds exactly what its
//! peers would read. [`Membership::export_view`] hands that out with its age,
//! and [`Membership::refresh_from_peer`] takes one from a peer when it is
//! young enough, falling back to the node's own [`Membership::refresh`] when
//! no peer has one. The age is the time since a **store** read, so a view
//! never gets older by being passed on without that showing. Nothing that
//! decides ownership consults the view: a takeover reads the lease itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use oss_format::{NodeLease, lease_key};

use super::lock;
use super::membership::Membership;
use super::reads::ViewCount;
use super::refresh::Refreshed;
use crate::error::ClusterError;

/// A node's view of the fleet as a peer hands it over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerView {
    /// The members live when the store was read.
    pub live: Vec<NodeLease>,
    /// The dead members that name write-log epochs.
    pub dead: Vec<NodeLease>,
    /// The members index's generation at that read.
    pub index_generation: u64,
    /// How long ago that read was, by the giver's clock, in milliseconds.
    pub age_millis: i64,
}

/// Where a node asks for a peer's view.
pub trait ViewSource: Send + Sync {
    /// One peer's view, or `None` when there was no peer or no answer;
    /// `attempt` counts the pulls of one refresh from 0.
    fn pull(&self, attempt: usize) -> Option<PeerView>;
}

/// Where a refresh got its view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A peer's view, no store request made.
    Peer,
    /// The node's own refresh.
    Store,
}

/// How many peers a refresh asks before it reads the store.
pub const PULL_ATTEMPTS: usize = 2;

/// What a node hands a peer: its view as of one store read or adoption.
#[derive(Debug)]
pub(crate) struct Snapshot {
    live: Arc<[NodeLease]>,
    dead: Vec<NodeLease>,
    index_generation: u64,
    /// When the store read behind it was made, by the lease clock.
    read_at: i64,
    /// The latest time any export saw: a clock that goes back is no clock
    /// to measure an age by, and the view is withheld until it is replaced.
    high_water: AtomicI64,
}

impl Membership {
    /// Records the view a peer may take: `refreshed` as of the store read at
    /// `read_at`.
    pub(super) fn set_snapshot(&self, refreshed: &Refreshed, generation: u64, read_at: i64) {
        // ALLOC: one snapshot a refresh, bounded by max_members.
        let snapshot = Arc::new(Snapshot {
            live: Arc::clone(&refreshed.live),
            dead: refreshed.dead_with_epochs.clone(),
            index_generation: generation,
            read_at,
            high_water: AtomicI64::new(self.clock.now_millis()),
        });
        *lock(&self.snapshot) = Some(snapshot);
    }

    /// This node's view and the age of the store read it derives from, or
    /// `None` before it has one or when the lease clock went backwards since.
    pub fn export_view(&self) -> Option<PeerView> {
        let snapshot = Arc::clone(lock(&self.snapshot).as_ref()?);
        let now = self.clock.now_millis();
        if snapshot.high_water.fetch_max(now, Ordering::AcqRel) > now || now < snapshot.read_at {
            return None;
        }
        self.reads.note_view(ViewCount::Served, 1);
        Some(PeerView {
            // ALLOC: one copy of the view, bounded by max_members.
            live: snapshot.live.to_vec(),
            // ALLOC: as above.
            dead: snapshot.dead.clone(),
            index_generation: snapshot.index_generation,
            age_millis: now.saturating_sub(snapshot.read_at),
        })
    }

    /// Refreshes from a peer's view when one is no older than
    /// `max_age_millis`, else as [`Membership::refresh`]. The node that
    /// writes the digest always reads the store: the digest is what it read.
    /// `next_refresh_millis` is the longest until this node refreshes again:
    /// a view with a member's copy that would run out before then, a skew
    /// margin after, or half a lifetime, is refused and the store read, so a
    /// live owner never looks gone for want of a fresher copy; each attempt
    /// is numbered so a source can ask the node with the freshest copies
    /// (the digest writer) first.
    /// A node that has never read the fleet cannot know it writes the digest,
    /// so a joiner takes its first view from a peer or a seed.
    ///
    /// # Errors
    ///
    /// As [`Membership::refresh`], which is the only part that makes a
    /// request.
    pub fn refresh_from_peer(
        &self,
        source: &dyn ViewSource,
        max_age_millis: i64,
        next_refresh_millis: i64,
    ) -> Result<(Refreshed, Origin), ClusterError> {
        let writing = {
            let view = lock(&self.view);
            view.refreshed_at.is_some() && self.writes_digest(&view, self.clock.now_millis(), None)
        };
        if !writing {
            for attempt in 0..PULL_ATTEMPTS {
                let Some(pulled) = source.pull(attempt) else {
                    self.reads.note_view(ViewCount::Unanswered, 1);
                    continue;
                };
                let now = self.clock.now_millis();
                let bounds = (max_age_millis, next_refresh_millis);
                let age = u64::try_from(pulled.age_millis).unwrap_or(0);
                if let Some(refreshed) = self.adopt(pulled, bounds, now) {
                    self.reads.note_view(ViewCount::Taken, 1);
                    self.reads.note_view(ViewCount::TakenAgeMillis, age);
                    return Ok((refreshed, Origin::Peer));
                }
                self.reads.note_view(ViewCount::Refused, 1);
            }
        }
        self.refresh().map(|refreshed| (refreshed, Origin::Store))
    }

    /// Takes `pulled` as the view if it is young, newer than the one held
    /// and not older than the index generation held; `None` otherwise.
    /// What a store refresh would see and a peer may not have: this node's
    /// own lease is laid over the answer, a lease that expired or was revoked
    /// while naming write-log epochs is a dead member, and an id that is not
    /// a node id, or repeats, is dropped. Of a live member, the later of the
    /// pulled copy and the one this node holds is kept. A view is refused
    /// whole when a copy would run out within `next_refresh_millis` and the
    /// skew margin (half a lifetime at least), or was live when the peer read
    /// it and has run out since; when it leaves out, or shows dead, a member
    /// this node holds a copy of that lasts that long; and when it was read
    /// before this node last dropped a held copy for news of a dead process.
    fn adopt(
        &self,
        pulled: PeerView,
        (max_age_millis, next_refresh_millis): (i64, i64),
        now: i64,
    ) -> Option<Refreshed> {
        let max = self.config.max_members;
        if !(0..=max_age_millis).contains(&pulled.age_millis)
            || pulled.live.len() > max
            || pulled.dead.len() > max
        {
            return None;
        }
        let read_at = now.saturating_sub(pulled.age_millis);
        let mut view = lock(&self.view);
        if view.source_read_at.is_some_and(|held| read_at < held)
            || read_at < view.peer_views_from
            || (view.index_generation != oss_blob::register::ABSENT_GENERATION
                && pulled.index_generation < view.index_generation)
        {
            return None;
        }
        // ALLOC: one entry a member, at most max_members.
        let mut live: std::collections::BTreeMap<String, NodeLease> = Default::default();
        // ALLOC: the dead members that name epochs, at most max_members.
        let mut dead: std::collections::BTreeMap<String, NodeLease> = Default::default();
        let own = lock(&self.own_lease).clone();
        let not_own = |id: &String| own.as_ref().is_none_or(|o| &o.node_id != id);
        let mut lapsed = false;
        let was_live = pulled.live.len();
        for (at, lease) in pulled.live.into_iter().chain(pulled.dead).enumerate() {
            if lease_key("", &lease.node_id).is_err() {
                continue;
            }
            let gone = lease.revoked || lease.is_expired_at(now);
            lapsed |= gone && !lease.revoked && at < was_live && not_own(&lease.node_id);
            let into = if !gone {
                &mut live
            } else if lease.names_epochs() {
                &mut dead
            } else {
                continue;
            };
            let later = into
                .get(&lease.node_id)
                .is_none_or(|held| lease.expires_at_millis > held.expires_at_millis);
            if later {
                into.insert(lease.node_id.clone(), lease);
            }
        }
        for (id, lease) in &mut live {
            if let Some(held) = view.last_read.get(id)
                && held.expires_at_millis > lease.expires_at_millis
            {
                // ALLOC: one lease a member this node holds a later copy of.
                *lease = held.clone();
            }
        }
        // The refusals of the doc comment; the horizon is at least half a
        // lifetime, what a store refresh keeps a copy for.
        let horizon = next_refresh_millis
            .saturating_add(self.skew_margin_millis())
            .max(self.config.ttl_millis / 2);
        let lasts = |l: &NodeLease| l.expires_at_millis.saturating_sub(now) >= horizon;
        let short = lapsed
            || live.values().any(|l| not_own(&l.node_id) && !lasts(l))
            || view.last_read.values().any(|held| {
                not_own(&held.node_id)
                    && !held.revoked
                    && lasts(held)
                    && !live.contains_key(&held.node_id)
            });
        if short {
            return None;
        }
        if let Some(own) = own.as_ref()
            && !own.is_expired_at(now)
        {
            dead.remove(&own.node_id);
            live.insert(own.node_id.clone(), own.clone());
        }
        dead.retain(|id, _| !live.contains_key(id));
        // ALLOC: the live members, at most max_members.
        let live: Vec<NodeLease> = live.into_values().collect();
        // ALLOC: the dead members that name epochs, at most max_members.
        let dead: Vec<NodeLease> = dead.into_values().collect();
        view.last_read.clear();
        view.dead_held.clear();
        for lease in &live {
            // ALLOC: one entry a member, at most max_members.
            view.last_read.insert(lease.node_id.clone(), lease.clone());
        }
        view.index_generation = pulled.index_generation;
        view.refreshed_at = Some(read_at);
        view.source_read_at = Some(read_at);
        // ALLOC: the dead members that name epochs, at most max_members.
        view.dead.clone_from(&dead);
        // ALLOC: as above.
        view.expired = dead.iter().map(super::dead_hold::DeadLease::of).collect();
        drop(view);
        let refreshed = self.publish(live, dead);
        self.set_snapshot(&refreshed, pulled.index_generation, read_at);
        Some(refreshed)
    }
}
