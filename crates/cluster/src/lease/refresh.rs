//! Refreshing the view of the fleet: the members index, the lease digest,
//! and a read of each lease whose copy has run out.
//!
//! Ported from `BlobLeaseMembership.java` (`refresh`, `refreshIfOlderThan`,
//! `writesDigest`, `mergeDigest`, `writeDigest`). A refresh of a steady
//! fleet is one read of the index: a lease copy whose own stamp is still in
//! the future cannot have become false, because an expiry only moves
//! forward. One node, the live member with the lowest id, reads every lease
//! each third of a lifetime and writes what it read to the digest (in a
//! large fleet every sixth, reading only leases due a renewal: see
//! `digest_pace`); the rest take leases from the digest instead of reading
//! each one. Nothing that
//! decides ownership consults this view: a takeover reads the lease itself
//! ([`super::LivenessOracle`]), so being wrong here costs a retry, never a
//! shard.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::SwapOutcome;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest, java_order, lease_key};

use super::dead_hold::{DeadHeld, DeadLease, Found, Member};
use super::membership::{Membership, index_bytes};
use super::{DEAD_LEASE_PRUNE_TTLS, LeaseConfig, LeaseRead, MembershipDelta, lock, same_member};
use crate::error::ClusterError;

/// What refreshes keep between them, and their buffers.
pub(crate) struct View {
    /// Each member's lease as last read, while its stamp is in the future.
    pub(super) last_read: HashMap<String, NodeLease>,
    /// When the last refresh ran, by the lease clock.
    pub(super) refreshed_at: Option<i64>,
    /// The index's generation at the last refresh.
    pub(super) index_generation: u64,
    /// When this node last read the digest, or wrote it.
    pub(super) digest_read_at: Option<i64>,
    pub(super) digest_written_at: Option<i64>,
    /// The live leases the last digest named.
    pub(super) digest_ids: Vec<String>,
    pub(super) lease: Vec<u8>,
    pub(super) write: Vec<u8>,
    pub(super) index: Vec<u8>,
    pub(super) digest: Vec<u8>,
    /// When the S3 reads this view derives from were made, by the lease
    /// clock: this refresh's time, or a peer's less the age it reported.
    pub(super) source_read_at: Option<i64>,
    /// The dead members naming write-log epochs, as the last refresh found them.
    pub(super) dead: Vec<NodeLease>,
    /// Dead members naming epochs, as read, until their next read is due.
    pub(super) dead_held: HashMap<String, DeadHeld>,
    /// Every listed dead lease not yet pruned, as the last refresh found it.
    pub(super) expired: Vec<DeadLease>,
    /// When this node last dropped a held copy for news of a dead or
    /// revoked process, by the lease clock: a peer's view read before then
    /// may still show that process live, so it is refused.
    pub(super) peer_views_from: i64,
}

impl View {
    pub(super) fn new(config: &LeaseConfig) -> Self {
        let digest = config
            .max_members
            .saturating_mul(MAX_LEASE_BYTES.saturating_add(4))
            .saturating_add(13);
        Self {
            // ALLOC: one entry a member, at most max_members.
            last_read: HashMap::new(),
            refreshed_at: None,
            index_generation: ABSENT_GENERATION,
            digest_read_at: None,
            digest_written_at: None,
            // ALLOC: one id a member, at most max_members.
            digest_ids: Vec::new(),
            // ALLOC: the refresh's buffers, once a node, bounded by max_members.
            lease: vec![0; MAX_LEASE_BYTES],
            // ALLOC: as above.
            write: vec![0; MAX_LEASE_BYTES],
            // ALLOC: as above.
            index: vec![0; index_bytes(config.max_members)],
            // ALLOC: as above.
            digest: vec![0; digest],
            source_read_at: None,
            // ALLOC: the dead members that name epochs, at most max_members.
            dead: Vec::new(),
            // ALLOC: as above.
            dead_held: HashMap::new(),
            // ALLOC: none until a refresh finds a dead lease.
            expired: Vec::new(),
            peer_views_from: i64::MIN,
        }
    }
}

/// What one refresh saw.
#[derive(Debug, Clone)]
pub struct Refreshed {
    /// The live members.
    pub live: Arc<[NodeLease]>,
    /// Who joined and left since the last refresh.
    pub delta: MembershipDelta,
    /// Members whose lease has run out or been revoked and still names
    /// write-log epochs, whether or not this node ever saw them live: the
    /// dead nodes whose shards a successor may still have to take. Read from
    /// the leases the refresh already reads.
    pub dead_with_epochs: Vec<NodeLease>,
}

impl Membership {
    /// Refreshes only if the view is older than `max_age_millis`, by the
    /// lease clock; within that age, a join or a clean leave is still seen
    /// by one read of the index's generation, made at most once a probe
    /// interval of wall-clock time. `None` when the view answered.
    ///
    /// # Errors
    ///
    /// As [`Membership::refresh`].
    pub fn refresh_if_older_than(
        &self,
        max_age_millis: i64,
    ) -> Result<Option<Refreshed>, ClusterError> {
        let now = self.clock.now_millis();
        let (refreshed_at, generation) = {
            let view = lock(&self.view);
            (view.refreshed_at, view.index_generation)
        };
        if refreshed_at.is_none_or(|at| now.saturating_sub(at) >= max_age_millis) {
            return self.refresh().map(Some);
        }
        {
            let mut probed = lock(&self.probed_at);
            if probed.is_some_and(|at| at.elapsed() < self.probe_interval) {
                return Ok(None);
            }
            *probed = Some(Instant::now());
        }
        let probe = {
            let mut view = lock(&self.view);
            self.reads.note(LeaseRead::Index);
            self.store.read_register(&self.index_key, &mut view.index)?
        };
        match probe {
            Some(read) if read.generation == generation => Ok(None),
            _ => self.refresh().map(Some),
        }
    }

    /// Reads who is live: the index, the digest when it saves reads, and
    /// each listed lease whose held copy has run out. Prunes a lease the
    /// index lists that is gone, or expired for ten lifetimes and naming no
    /// write-log epoch. A lease whose read fails keeps the copy this view
    /// holds while that copy is live, else is skipped; nothing about safety
    /// depends on it.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Blob`] when the index cannot be read;
    /// [`ClusterError::Format`] for an index that does not parse.
    pub fn refresh(&self) -> Result<Refreshed, ClusterError> {
        self.refresh_naming(&[])
    }

    /// [`Membership::refresh`], and also the leases of `named` that the
    /// index does not list yet, one read each: a joiner a provider names is
    /// seen before the index does. A name that is not a node id is dropped
    /// unread, and a named lease that is missing is neither pruned nor
    /// marked. At most `max_members` leases are read in all.
    ///
    /// # Errors
    ///
    /// As [`Membership::refresh`].
    pub fn refresh_naming(&self, named: &[String]) -> Result<Refreshed, ClusterError> {
        let mut view = lock(&self.view);
        let view = &mut *view;
        let now = self.clock.now_millis();
        let index = self.read_index(&mut view.index)?;
        let ids = match &index {
            Some((generation, ids)) => {
                view.index_generation = *generation;
                ids.clone()
            }
            // ALLOC: none.
            None => Vec::new(),
        };
        let writing_digest =
            self.writes_digest(view, now, index.is_some().then_some(ids.as_slice()));
        if !writing_digest {
            self.merge_digest(view, &ids, now);
        }
        let listed = ids.len();
        let mut ids = ids;
        for id in named {
            if ids.len() < self.config.max_members && !ids.contains(id) && lease_key("", id).is_ok()
            {
                // ALLOC: one id a named lease, at most max_members.
                ids.push(id.clone());
            }
        }
        let policy = lock(&self.dead_policy).clone();
        let own = lock(&self.own_lease).as_ref().map(|l| l.node_id.clone());
        let mut found = Found::default();
        // ALLOC: the ids a held dead copy stands in for, at most max_members.
        let mut deferred: Vec<usize> = Vec::new();
        let fast = writing_digest && self.digest_fast();
        for (at, id) in ids.iter().enumerate() {
            if let Some(known) = view.last_read.get(id)
                && if writing_digest {
                    fast && self.digest_keeps(known, own.as_deref(), now)
                } else {
                    !self.run_down(known, now)
                }
            {
                found.live.push(known.clone());
                continue;
            }
            if policy.is_some()
                && own.as_ref() != Some(id)
                && !named.contains(id)
                && view.dead_held.get(id).is_some_and(|h| !h.due(now))
            {
                deferred.push(at);
                continue;
            }
            let why = match view.last_read.get(id) {
                Some(_) if writing_digest => LeaseRead::Writer,
                Some(_) => LeaseRead::RunDown,
                None if at >= listed => LeaseRead::Named,
                None if view.expired.iter().any(|d| &d.node_id == id) => LeaseRead::Dead,
                None => LeaseRead::Unheld,
            };
            let read = self.read_member(view, id, now, (index.is_some() && at < listed, why));
            self.settle(view, id, read, now, policy.is_some(), &mut found);
        }
        // Each held copy is read again only by a node that may reap its
        // owner under the view this refresh has just built.
        let mut oldest = now;
        for at in deferred {
            let Some(id) = ids.get(at) else { continue };
            let may_reap = policy.as_ref().is_some_and(|p| p(id, &found.live));
            let Some(held) = view.dead_held.get(id).filter(|_| !may_reap) else {
                let indexed = index.is_some() && at < listed;
                let read = self.read_member(view, id, now, (indexed, LeaseRead::Reap));
                self.settle(view, id, read, now, true, &mut found);
                continue;
            };
            oldest = oldest.min(held.read_at);
            found.expired.push(DeadLease::of(&held.lease));
            // ALLOC: as above.
            found.dead.push(held.lease.clone());
        }
        let Found {
            live,
            prunable,
            dead,
            expired,
        } = found;
        view.expired = expired;
        if let Some((generation, ids)) = &index
            && !prunable.is_empty()
        {
            self.prune(view, ids, *generation, &prunable);
        }
        view.last_read.retain(|id, _| ids.contains(id));
        view.dead_held.retain(|id, _| ids.contains(id));
        view.refreshed_at = Some(now);
        if writing_digest {
            self.write_digest(view, &live, now);
        }
        view.source_read_at = Some(now);
        // ALLOC: the dead members that name epochs, at most max_members.
        view.dead.clone_from(&dead);
        let refreshed = self.publish(live, dead);
        self.set_snapshot(&refreshed, view.index_generation, oldest);
        Ok(refreshed)
    }

    /// Makes `live` the observed view and reports what changed since the
    /// last one.
    pub(super) fn publish(&self, live: Vec<NodeLease>, dead: Vec<NodeLease>) -> Refreshed {
        // ALLOC: the live members, once a refresh.
        let live: Arc<[NodeLease]> = Arc::from(live);
        let previous = std::mem::replace(&mut *lock(&self.observed), Arc::clone(&live));
        let joined = live
            .iter()
            .filter(|l| !previous.iter().any(|p| same_member(p, l)))
            .cloned();
        let left = previous
            .iter()
            .filter(|p| !live.iter().any(|l| same_member(p, l)))
            .cloned();
        let delta = MembershipDelta {
            // ALLOC: the members that joined, at most max_members.
            joined: joined.collect(),
            // ALLOC: the members that left, at most max_members.
            left: left.collect(),
        };
        Refreshed {
            live,
            delta,
            dead_with_epochs: dead,
        }
    }

    /// Whether a held copy of a lease is due to be read again: it has less
    /// than half a lifetime left. A node renews every third of a lifetime
    /// and refreshes as often, a tick late, so a copy kept until it ran out
    /// would be judged expired by the view for the last tick or two of its
    /// life while its owner had renewed it more than once.
    fn run_down(&self, held: &NodeLease, now: i64) -> bool {
        held.expires_at_millis.saturating_sub(now) < self.config.ttl_millis / 2
    }

    /// Reads one listed member's lease.
    fn read_member(
        &self,
        view: &mut View,
        id: &str,
        now: i64,
        (indexed, why): (bool, LeaseRead),
    ) -> Result<Member, ClusterError> {
        let key = self.lease_key(id)?;
        let Some((generation, lease)) = self.read_lease(&key, &mut view.lease, why)? else {
            // Listed and gone: a clean leave whose index swap was lost.
            // Claimed by a marker first, so a renewal racing the prune moves
            // the generation and re-enrols.
            if !indexed {
                return Ok(Member::Kept);
            }
            let marker = NodeLease::new(id, "", "", 0);
            let len = marker.write(&mut view.write)?;
            let value = view.write.get(..len).unwrap_or_default();
            // The read found it gone: a failed marker write keeps nothing.
            return Ok(match self.store.create_register(&key, value) {
                Ok(SwapOutcome::Applied(generation)) => Member::Prunable(generation),
                Ok(SwapOutcome::Conflict(_)) | Err(_) => Member::Kept,
            });
        };
        if !lease.is_expired_at(now) {
            // ALLOC: one lease a live member read, bounded by MAX_LEASE_BYTES.
            return Ok(Member::Live(Box::new(lease)));
        }
        let dead_for = now.saturating_sub(lease.expires_at_millis);
        let long_dead = dead_for >= DEAD_LEASE_PRUNE_TTLS.saturating_mul(self.config.ttl_millis);
        // Never one that names write-log epochs or may hold quorum log
        // epochs: it is the only place a successor finds them.
        if lease.names_epochs() {
            // ALLOC: one lease a dead member that names epochs.
            return Ok(Member::Dead(Box::new(lease)));
        }
        if !indexed || !long_dead {
            // ALLOC: one lease a dead member kept, bounded by MAX_LEASE_BYTES.
            return Ok(Member::Expired(Box::new(lease)));
        }
        // The same value swapped, so the generation moves and a renewal
        // racing this prune finds it moved and enrols again.
        let len = lease.write(&mut view.write)?;
        let value = view.write.get(..len).unwrap_or_default();
        // The read found it long dead: a failed swap keeps nothing.
        Ok(match self.store.swap_register(&key, generation, value) {
            Ok(SwapOutcome::Applied(generation)) => Member::Prunable(generation),
            Ok(SwapOutcome::Conflict(_)) | Err(_) => Member::Kept,
        })
    }

    /// Unlists the claimed leases from the index read at `generation`, and
    /// deletes them where conditional deletes are verified. Failures leave
    /// them unlisted or listed: a retained lease costs storage, never a
    /// recurring read past the next prune.
    fn prune(&self, view: &mut View, ids: &[String], generation: u64, prunable: &[(String, u64)]) {
        let remaining = ids
            .iter()
            .filter(|id| !prunable.iter().any(|(p, _)| p == *id))
            .cloned();
        // ALLOC: the remaining ids, at most max_members.
        let remaining: Vec<String> = remaining.collect();
        let unlisted = matches!(
            self.write_index(&remaining, generation, &mut view.index),
            Ok(SwapOutcome::Applied(_))
        );
        if unlisted && self.config.conditional_deletes {
            for (id, generation) in prunable {
                if let Ok(key) = self.lease_key(id) {
                    let _ = self.store.delete_register(&key, *generation);
                }
            }
        }
    }

    /// Whether this node writes the digest on this refresh: it holds a live
    /// lease, no member live at the last refresh has a lower id, and a third
    /// of a lifetime has passed since it last wrote (a sixth from
    /// `serverless.lease.digest.fast_min_members` live members). Two nodes that both
    /// think so for a moment each write a correct digest. With `listed`, the
    /// ids the index names as just read, a member the index no longer names
    /// does not count: a verdict removed it, so the next-lowest id writes at
    /// this refresh instead of one refresh later. A dead writer a verdict
    /// left listed counts until the copy held reads revoked: the verdict
    /// taker and a node told of it read that lease again at once.
    pub(super) fn writes_digest(&self, view: &View, now: i64, listed: Option<&[String]>) -> bool {
        let own = lock(&self.own_lease);
        let Some(own) = own.as_ref() else {
            return false;
        };
        let ttl = self.config.ttl_millis;
        let every = self.digest_every(self.digest_fast());
        if own.is_expired_at(now)
            || view
                .digest_written_at
                .is_some_and(|at| now.saturating_sub(at) < every)
        {
            return false;
        }
        // Live at the last refresh, judged with a lifetime of slack: the copy
        // held may have run out without the node having gone.
        !lock(&self.observed).iter().any(|m| {
            !m.revoked
                && listed.is_none_or(|ids| ids.contains(&m.node_id))
                && now.saturating_sub(m.expires_at_millis) < ttl
                && java_order(&m.node_id, &own.node_id).is_lt()
        })
    }

    /// Takes from the digest every listed lease later than the copy held.
    /// Read only when a lease the last digest named (or, with none, any
    /// lease) has run out here, and at most once a tenth of a lifetime. An
    /// unreadable digest is no digest.
    fn merge_digest(&self, view: &mut View, ids: &[String], now: i64) {
        let named = if view.digest_ids.is_empty() {
            ids
        } else {
            &view.digest_ids
        };
        let due = named.iter().any(|id| {
            ids.contains(id)
                && view
                    .last_read
                    .get(id)
                    .is_none_or(|held| self.run_down(held, now))
        });
        let recent = view
            .digest_read_at
            .is_some_and(|at| now.saturating_sub(at) < self.config.ttl_millis / 10);
        if !due || recent {
            return;
        }
        view.digest_read_at = Some(now);
        view.digest_ids.clear();
        self.reads.note(LeaseRead::Digest);
        let Ok(Some(read)) = self.store.read_register(&self.digest_key, &mut view.digest) else {
            return;
        };
        let Ok(digest) = decode_digest(view.digest.get(..read.len).unwrap_or_default()) else {
            return;
        };
        for lease in digest.leases {
            if !ids.contains(&lease.node_id) || lease.is_expired_at(now) {
                continue;
            }
            // ALLOC: one id a member, at most max_members.
            view.digest_ids.push(lease.node_id.clone());
            let later = view
                .last_read
                .get(&lease.node_id)
                .is_none_or(|held| lease.expires_at_millis > held.expires_at_millis);
            if later {
                // ALLOC: one entry a member, at most max_members.
                view.last_read.insert(lease.node_id.clone(), lease);
            }
        }
    }

    /// Writes what this refresh read, against whatever digest is stored;
    /// losing the swap means another node wrote one.
    fn write_digest(&self, view: &mut View, live: &[NodeLease], now: i64) {
        view.digest_written_at = Some(now);
        view.digest_read_at = Some(now);
        // ALLOC: one id a member, at most max_members.
        view.digest_ids = live.iter().map(|l| l.node_id.clone()).collect();
        // The stored digest is read for its generation first, then the
        // buffer is reused for the new one.
        self.reads.note(LeaseRead::Digest);
        let current = match self.store.read_register(&self.digest_key, &mut view.digest) {
            Ok(read) => read.map(|r| r.generation),
            Err(_) => return,
        };
        let Ok(len) = encode_digest(now, live, &mut view.digest) else {
            return;
        };
        let value = view.digest.get(..len).unwrap_or_default();
        let _ = match current {
            None => self.store.create_register(&self.digest_key, value),
            Some(generation) => self
                .store
                .swap_register(&self.digest_key, generation, value),
        };
    }
}
