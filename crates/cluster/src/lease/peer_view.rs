//! The fleet view pulled from a peer instead of read from the store (ADR 0113,
//! stage 1).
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
use oss_types::settings::{BoolSetting, Scope};

use super::lock;
use super::membership::Membership;
use super::refresh::Refreshed;
use crate::error::ClusterError;

/// `serverless.lease.peer_view`: take the fleet view from a peer when one
/// holds a young one, and read the store only when none does. Default
/// `false` until measured on a fleet (the switch rule); read when a node starts.
pub const PEER_VIEW: BoolSetting = BoolSetting::new(
    "serverless.lease.peer_view",
    false,
    Scope::Node,
    "Take the fleet's lease view from a peer that read the store within one refresh period, \
     and read the store only when no peer has one. Read when a node starts.",
);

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
    /// One peer's view, or `None` when there was no peer or no answer.
    fn pull(&self) -> Option<PeerView>;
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
    ///
    /// # Errors
    ///
    /// As [`Membership::refresh`], which is the only part that makes a request.
    pub fn refresh_from_peer(
        &self,
        source: &dyn ViewSource,
        max_age_millis: i64,
    ) -> Result<(Refreshed, Origin), ClusterError> {
        let writing = {
            let view = lock(&self.view);
            self.writes_digest(&view, self.clock.now_millis())
        };
        if !writing {
            for _ in 0..PULL_ATTEMPTS {
                let Some(pulled) = source.pull() else {
                    continue;
                };
                let now = self.clock.now_millis();
                if let Some(refreshed) = self.adopt(pulled, max_age_millis, now) {
                    return Ok((refreshed, Origin::Peer));
                }
            }
        }
        self.refresh().map(|refreshed| (refreshed, Origin::Store))
    }

    /// Takes `pulled` as the view if it is young, newer than the one held
    /// and not older than the index generation held; `None` otherwise.
    /// What a store refresh would see and a peer may not have: this node's
    /// own lease is laid over the answer, a lease that expired or was revoked
    /// while naming write-log epochs is a dead member, and an id that is not
    /// a node id, or repeats, is dropped.
    fn adopt(&self, pulled: PeerView, max_age_millis: i64, now: i64) -> Option<Refreshed> {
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
            || (view.index_generation != oss_blob::register::ABSENT_GENERATION
                && pulled.index_generation < view.index_generation)
        {
            return None;
        }
        // ALLOC: one entry a member, at most max_members.
        let mut live: std::collections::BTreeMap<String, NodeLease> = Default::default();
        // ALLOC: the dead members that name epochs, at most max_members.
        let mut dead: std::collections::BTreeMap<String, NodeLease> = Default::default();
        for lease in pulled.live.into_iter().chain(pulled.dead) {
            if lease_key("", &lease.node_id).is_err() {
                continue;
            }
            let gone = lease.revoked || lease.is_expired_at(now);
            let into = if !gone {
                &mut live
            } else if !lease.node_log.is_empty() {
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
        if let Some(own) = lock(&self.own_lease).as_ref()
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
        for lease in &live {
            // ALLOC: one entry a member, at most max_members.
            view.last_read.insert(lease.node_id.clone(), lease.clone());
        }
        view.index_generation = pulled.index_generation;
        view.refreshed_at = Some(read_at);
        view.source_read_at = Some(read_at);
        // ALLOC: the dead members that name epochs, at most max_members.
        view.dead.clone_from(&dead);
        drop(view);
        let refreshed = self.publish(live, dead);
        self.set_snapshot(&refreshed, pulled.index_generation, read_at);
        Some(refreshed)
    }
}
