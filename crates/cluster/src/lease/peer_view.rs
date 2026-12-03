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

use oss_format::NodeLease;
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

impl Membership {
    /// This node's view and the age of the store read it derives from, or
    /// `None` before it has one.
    pub fn export_view(&self) -> Option<PeerView> {
        let now = self.clock.now_millis();
        let view = lock(&self.view);
        let read_at = view.source_read_at?;
        // ALLOC: one copy of the view, bounded by max_members.
        let live = lock(&self.observed).to_vec();
        Some(PeerView {
            live,
            // ALLOC: as above.
            dead: view.dead.clone(),
            index_generation: view.index_generation,
            age_millis: now.saturating_sub(read_at).max(0),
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
        let now = self.clock.now_millis();
        let writing = {
            let view = lock(&self.view);
            self.writes_digest(&view, now)
        };
        if !writing {
            for _ in 0..PULL_ATTEMPTS {
                let Some(pulled) = source.pull() else {
                    break;
                };
                if let Some(refreshed) = self.adopt(pulled, max_age_millis, now) {
                    return Ok((refreshed, Origin::Peer));
                }
            }
        }
        self.refresh().map(|refreshed| (refreshed, Origin::Store))
    }

    /// Takes `pulled` as the view if it is young and not older than the
    /// index generation held; `None` otherwise.
    fn adopt(&self, pulled: PeerView, max_age_millis: i64, now: i64) -> Option<Refreshed> {
        let max = self.config.max_members;
        if !(0..=max_age_millis).contains(&pulled.age_millis)
            || pulled.live.len() > max
            || pulled.dead.len() > max
        {
            return None;
        }
        let mut view = lock(&self.view);
        if view.index_generation != oss_blob::register::ABSENT_GENERATION
            && pulled.index_generation < view.index_generation
        {
            return None;
        }
        let live: Vec<NodeLease> = pulled
            .live
            .into_iter()
            .filter(|l| !l.revoked && !l.is_expired_at(now))
            .collect();
        view.last_read.clear();
        for lease in &live {
            // ALLOC: one entry a member, at most max_members.
            view.last_read.insert(lease.node_id.clone(), lease.clone());
        }
        view.index_generation = pulled.index_generation;
        view.refreshed_at = Some(now);
        view.source_read_at = Some(now.saturating_sub(pulled.age_millis));
        // ALLOC: the dead members that name epochs, at most max_members.
        view.dead.clone_from(&pulled.dead);
        drop(view);
        Some(self.publish(live, pulled.dead))
    }
}
