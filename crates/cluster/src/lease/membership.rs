//! A node's own lease: renewing it, letting it go, revoking a dead peer's,
//! and the no-I/O checks the write path fences on.
//!
//! Ported from `BlobLeaseMembership.java` (`renew`, `revokedUnderneath`,
//! `revoke`, `enrol`, `release`, `read`, `enrolledIds`, `forgetNodeLog`,
//! `selfLeaseValidAt`, `selfLeaseLapsedAt`, `current`).

mod count;
mod home;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{
    MAX_LEASE_BYTES, MAX_NODE_ID_BYTES, NodeLease, encode_members, java_order, lease_digest_key,
    members_index_key,
};

mod view;

use super::heartbeat::answers_heartbeats;
use super::refresh::View;
use super::{
    ENROL_ATTEMPTS, GENERATION_PROBE_INTERVAL, LeaseClock, LeaseConfig, SKEW_MARGIN_DIVISOR, lock,
    renewed_until,
};
use crate::error::ClusterError;

/// What only this node's renewals and release touch, held across their
/// requests: two renewals at once would each expect the other's generation.
struct Own {
    /// The generation this node last wrote its lease at.
    generation: u64,
    /// Whether this node is on the members index, as far as it knows.
    enrolled: bool,
    /// Whether the next enrolment must swap the index even if it lists this
    /// node: the lease register moved underneath, maybe by a prune.
    force_swap: bool,
    read: Vec<u8>,
    write: Vec<u8>,
    index: Vec<u8>,
}

/// One node's view of the fleet's leases, and its own lease.
pub struct Membership {
    pub(super) store: Arc<dyn StateStore>,
    pub(super) clock: Arc<dyn LeaseClock>,
    pub(super) config: LeaseConfig,
    pub(super) base: String,
    pub(super) index_key: String,
    pub(super) digest_key: String,
    skew_margin: AtomicI64,
    /// From how many live members the digest goes twice a period; 0 never.
    pub(super) digest_fast_min: AtomicUsize,
    pub(super) reads: Arc<super::LeaseReadCounts>,
    /// Whether a refused connect to a same-id holder lets a restart take it over.
    takeover_probe: AtomicBool,
    own: Mutex<Own>,
    /// The lease this node last renewed, in its own view while unexpired.
    pub(super) own_lease: Mutex<Option<NodeLease>>,
    /// The expiry this node last stamped, 0 before its first renewal.
    pub(super) own_expires: AtomicI64,
    /// Whether the last renewal that landed said this node answers
    /// heartbeats, so a verdict may revoke it two renewals behind.
    pub(super) fence_early: AtomicBool,
    /// Set when this process learnt its lease was revoked, until a renewal lands.
    pub(super) revoked_seen: AtomicBool,
    /// Set when this node should renew its lease at the next tick.
    pub(super) renew_soon: AtomicBool,
    /// Set when a peer's dead notice asks for a fleet refresh at the next tick.
    pub(super) refresh_soon: AtomicBool,
    /// Set when a renewal found the lease revoked, lapsed or its register
    /// moved underneath, until the node has let go of what it held.
    pub(super) release_due: AtomicBool,
    /// Set while this node's last renewal did not land for a cause a retry
    /// can clear.
    pub(super) renew_failing: AtomicBool,
    /// Until when takeovers wait after a lapse (see `outage_grace`); MIN off.
    pub(super) outage_grace: AtomicI64,
    /// The lifetime stamped on this node's lease when longer than the lease time, else 0.
    pub(super) stamp_millis: AtomicI64,
    /// The lifetime the last renewal stamped, 0 before the first.
    pub(super) stamped_millis: AtomicI64,
    /// Whether this node's lease says it answers heartbeats.
    pub(super) advertise_heartbeat: AtomicBool,
    pub(super) view: Mutex<View>,
    pub(super) dead_policy: Mutex<Option<super::DeadReadPolicy>>,
    pub(super) observed: Mutex<Arc<[NodeLease]>>,
    /// What a peer is handed: the view as of the last store read or adoption,
    /// behind a lock of its own so a peer is never kept waiting on a refresh.
    pub(super) snapshot: Mutex<Option<Arc<super::peer_view::Snapshot>>>,
    pub(super) probed_at: Mutex<Option<Instant>>,
    pub(super) probe_interval: Duration,
}

/// The bytes an index naming `members` ids may take.
pub(super) fn index_bytes(members: usize) -> usize {
    members.saturating_mul(MAX_NODE_ID_BYTES.saturating_add(1))
}

impl Membership {
    /// Membership over the leases under `base` (empty, or ending in `/`) of
    /// `store`.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Format`] for a base that is not empty and does not
    /// end in `/`, or a lifetime that is not positive.
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        clock: Arc<dyn LeaseClock>,
        config: LeaseConfig,
    ) -> Result<Self, ClusterError> {
        if config.ttl_millis <= 0 {
            return Err(ClusterError::Format(oss_format::FormatError::Corrupt {
                what: "lease config",
                reason: "a lease lifetime is positive",
            }));
        }
        Ok(Self {
            // ALLOC: one adapter, once a node.
            store: Arc::new(BlobState::new(store)),
            clock,
            config,
            // ALLOC: the base, once a node.
            base: base.to_owned(),
            index_key: members_index_key(base)?,
            digest_key: lease_digest_key(base)?,
            skew_margin: AtomicI64::new(config.ttl_millis / SKEW_MARGIN_DIVISOR),
            digest_fast_min: AtomicUsize::new(0),
            reads: Arc::default(),
            takeover_probe: AtomicBool::new(true),
            own: Mutex::new(Own {
                generation: ABSENT_GENERATION,
                enrolled: false,
                force_swap: false,
                // ALLOC: two lease buffers and an index buffer, once a node.
                read: vec![0; MAX_LEASE_BYTES],
                // ALLOC: as above.
                write: vec![0; MAX_LEASE_BYTES],
                // ALLOC: as above, bounded by max_members.
                index: vec![0; index_bytes(config.max_members)],
            }),
            own_lease: Mutex::new(None),
            own_expires: AtomicI64::new(0),
            fence_early: AtomicBool::new(false),
            revoked_seen: AtomicBool::new(false),
            renew_soon: AtomicBool::new(false),
            refresh_soon: AtomicBool::new(false),
            release_due: AtomicBool::new(false),
            renew_failing: AtomicBool::new(false),
            outage_grace: AtomicI64::new(i64::MIN),
            stamp_millis: AtomicI64::new(0),
            stamped_millis: AtomicI64::new(0),
            advertise_heartbeat: AtomicBool::new(false),
            view: Mutex::new(View::new(&config)),
            dead_policy: Mutex::new(None),
            observed: Mutex::new(Arc::from([])),
            snapshot: Mutex::new(None),
            probed_at: Mutex::new(None),
            probe_interval: GENERATION_PROBE_INTERVAL,
        })
    }

    /// The same, answering every young-snapshot call with a probe of the
    /// index at most once `interval` (one second by default).
    #[must_use]
    pub fn with_probe_interval(mut self, interval: Duration) -> Self {
        self.probe_interval = interval;
        self
    }

    /// Sets whether a node restarted under the id of a holder whose port
    /// refuses a connect takes the lease over at once (default on); off, it
    /// waits for the lease to expire as a duplicate.
    pub fn set_takeover_probe(&self, on: bool) {
        self.takeover_probe.store(on, Ordering::Relaxed);
    }

    /// The lease lifetime this stamps.
    pub fn ttl_millis(&self) -> i64 {
        self.config.ttl_millis
    }

    /// How much earlier than its stamped expiry this node stops trusting its
    /// own lease: `ttl / 32` unless set.
    pub fn skew_margin_millis(&self) -> i64 {
        self.skew_margin.load(Ordering::Relaxed)
    }

    /// Sets the skew margin, for an operator with worse clocks.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Format`] for a margin outside `[0, ttl)`.
    pub fn set_skew_margin_millis(&self, margin: i64) -> Result<(), ClusterError> {
        if !(0..self.config.ttl_millis).contains(&margin) {
            return Err(ClusterError::Format(oss_format::FormatError::Corrupt {
                what: "lease config",
                reason: "the skew margin is within [0, ttl)",
            }));
        }
        self.skew_margin.store(margin, Ordering::Relaxed);
        Ok(())
    }

    /// Writes the members index naming `ids` through `buf`: swapped from
    /// `expected`, or created when that is [`ABSENT_GENERATION`].
    pub(super) fn write_index(
        &self,
        ids: &[String],
        expected: u64,
        buf: &mut [u8],
    ) -> Result<SwapOutcome, ClusterError> {
        let len = encode_members(ids, buf)?;
        let value = buf.get(..len).unwrap_or_default();
        Ok(if expected == ABSENT_GENERATION {
            self.store.create(&self.index_key, value)?
        } else {
            self.store.swap(&self.index_key, expected, value)?
        })
    }

    /// Writes or renews this node's lease, stamping its expiry at
    /// `now + ttl`, and returns the lease as written. A swap from the
    /// generation this node last wrote: one request once enrolled.
    ///
    /// This does not check whether the lease had lapsed: a node whose lease
    /// lapsed has lost every shard it held, and must let go of them before
    /// it renews ([`Membership::self_lapsed_at`] is the question to ask
    /// first).
    ///
    /// # Errors
    ///
    /// [`ClusterError::Revoked`] when a successor revoked this process's
    /// lease, which is not written over: the next renewal starts afresh.
    /// [`ClusterError::Duplicate`] when another live process at another
    /// address holds the id. [`ClusterError::Contended`] when the register
    /// moved again under the retry. [`ClusterError::Blob`] when the store
    /// fails, and [`ClusterError::Format`] for a lease or index that does
    /// not fit its bound.
    pub fn renew(&self, lease: &NodeLease) -> Result<NodeLease, ClusterError> {
        let before = self.own_expires_at_millis();
        let renewed = self.renew_once(lease);
        self.note_renewal(&renewed, before);
        renewed
    }

    fn renew_once(&self, lease: &NodeLease) -> Result<NodeLease, ClusterError> {
        let mut own = lock(&self.own);
        let own = &mut *own;
        let now = self.clock.now_millis();
        // Ran out before this renewal: a peer may hold the shards unrevoked.
        if self.self_lapsed_at(now) {
            self.release_due.store(true, Ordering::Release);
        }
        let stamp = self.stamp_lifetime_millis();
        let renewed =
            self.with_handler_role(renewed_until(lease, now.saturating_add(stamp), Some(stamp)));
        let key = self.lease_key(&lease.node_id)?;
        let len = renewed.write(&mut own.write)?;
        let value = own.write.get(..len).unwrap_or_default();
        // A first write is a create, one request; a swap from an absent
        // generation would read first.
        let mut outcome = if own.generation == ABSENT_GENERATION {
            self.store.create(&key, value)?
        } else {
            self.store.swap(&key, own.generation, value)?
        };
        if let SwapOutcome::Conflict(_) = outcome {
            if own.generation != ABSENT_GENERATION
                && self.revoked_underneath(&key, lease, &mut own.read)
            {
                own.generation = ABSENT_GENERATION;
                own.enrolled = false;
                self.renew_soon.store(true, Ordering::Release);
                self.revoked_seen.store(true, Ordering::Release);
                self.release_due.store(true, Ordering::Release);
                return Err(ClusterError::Revoked {
                    // ALLOC: the id, once a revocation.
                    node_id: lease.node_id.clone(),
                });
            }
            self.reads.note(super::LeaseRead::Own);
            // Our own renewal that landed with its answer lost: see `own_copy`.
            let mut own_copy = false;
            let actual = match self.store.read(&key, &mut own.read)? {
                Some(read) => {
                    // An unreadable lease is not a duplicate: retry against
                    // whatever generation is stored.
                    let stored = own.read.get(..read.len).unwrap_or_default();
                    let parsed = NodeLease::parse(stored);
                    own_copy = super::nudge::own_copy(&parsed, lease, now);
                    if let Ok(other) = parsed
                        && other.ephemeral_id != lease.ephemeral_id
                        && other.expires_at_millis > now
                        && other.address != lease.address
                        && !(self.takeover_probe.load(Ordering::Relaxed)
                            && super::early_revoke::holder_is_gone(&other.address))
                    {
                        return Err(ClusterError::Duplicate {
                            node_id: other.node_id,
                            other_ephemeral_id: other.ephemeral_id,
                            other_address: other.address,
                        });
                    }
                    read.generation
                }
                None => ABSENT_GENERATION,
            };
            // The register moved underneath, most often because a refresh
            // pruned it while this node was away: a node that held a lease
            // and finds it gone may have been replaced. Noted before the
            // swap, so a swap whose answer is lost cannot drop it.
            if own.generation != ABSENT_GENERATION && !own_copy {
                self.release_due.store(true, Ordering::Release);
            }
            outcome = self.store.swap(&key, actual, value)?;
            if let SwapOutcome::Conflict(_) = outcome {
                return Err(ClusterError::Contended);
            }
            // Whatever it remembered about being enrolled is no evidence now.
            own.enrolled = false;
            own.force_swap = true;
        }
        if let SwapOutcome::Applied(generation) = outcome {
            own.generation = generation;
        }
        // This renewal is the one a request asked for, unless the stamp
        // changed while it ran: then the lease in the store has the old one.
        self.stamped_millis.store(stamp, Ordering::Release);
        if self.stamp_lifetime_millis() == stamp {
            self.renew_soon.store(false, Ordering::Release);
        }
        self.fence_early
            .store(answers_heartbeats(&renewed), Ordering::Release);
        self.own_expires
            .store(renewed.expires_at_millis, Ordering::Release);
        self.revoked_seen.store(false, Ordering::Release);
        // ALLOC: one lease copy a renewal, bounded by MAX_LEASE_BYTES.
        *lock(&self.own_lease) = Some(renewed.clone());
        if !own.enrolled && self.enrol(&lease.node_id, own)? {
            own.enrolled = true;
            own.force_swap = false;
        }
        Ok(renewed)
    }

    /// Whether the register holds a revoked copy of this very process's
    /// lease. A lease removed by a release or a prune is not, nor is an
    /// unreadable one.
    fn revoked_underneath(&self, key: &str, lease: &NodeLease, buf: &mut [u8]) -> bool {
        matches!(
            self.read_lease(key, buf, super::LeaseRead::Own),
            Ok(Some((_, stored))) if stored.revoked && stored.ephemeral_id == lease.ephemeral_id
        )
    }

    /// Adds `node_id` to the members index; true once it is there. A few
    /// attempts with a short random pause between them, since a co-started
    /// fleet contends on this one register; one that loses them all tries
    /// again on its next renewal.
    fn enrol(&self, node_id: &str, own: &mut Own) -> Result<bool, ClusterError> {
        for attempt in 0..ENROL_ATTEMPTS {
            if attempt > 0 {
                self.clock.pause(jitter(attempt));
            }
            let (generation, mut ids) = self
                .read_index(&mut own.index)?
                // ALLOC: none until an id is added.
                .unwrap_or((ABSENT_GENERATION, Vec::new()));
            let at = ids.binary_search_by(|id| java_order(id, node_id));
            match at {
                Ok(_) if !own.force_swap && generation != ABSENT_GENERATION => return Ok(true),
                Ok(_) => {}
                // ALLOC: one id, within the index's bound.
                Err(at) => ids.insert(at, node_id.to_owned()),
            }
            if let SwapOutcome::Applied(_) = self.write_index(&ids, generation, &mut own.index)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether this node is on the members index, as far as it knows: true
    /// once an enrolment succeeded since the register last moved under it.
    pub fn is_enrolled(&self) -> bool {
        lock(&self.own).enrolled
    }

    /// The expiry this node last stamped on its own lease, 0 before the
    /// first renewal.
    pub fn own_expires_at_millis(&self) -> i64 {
        self.own_expires.load(Ordering::Acquire)
    }

    /// Removes this node's lease on a clean shutdown, so peers need not
    /// wait out its lifetime: the lease swapped to expire at 0, the node
    /// taken off the index, and the register deleted where conditional
    /// deletes are verified and it names no write-log epoch. A lease of
    /// another process under this id is left alone.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Blob`] when the store fails; [`ClusterError::Format`]
    /// for a lease or index that does not parse.
    pub fn release(&self, node_id: &str) -> Result<(), ClusterError> {
        let mut own = lock(&self.own);
        let own = &mut *own;
        let key = self.lease_key(node_id)?;
        let index = self.read_index(&mut own.index)?;
        if let Some((generation, stored)) =
            self.read_lease(&key, &mut own.read, super::LeaseRead::Own)?
        {
            let mine = lock(&self.own_lease).as_ref().is_none_or(|own_lease| {
                own_lease.node_id != node_id || own_lease.ephemeral_id == stored.ephemeral_id
            });
            if !mine {
                return Ok(());
            }
            let released = renewed_until(&stored, 0, None);
            let len = released.write(&mut own.write)?;
            let value = own.write.get(..len).unwrap_or_default();
            let SwapOutcome::Applied(released_at) = self.store.swap(&key, generation, value)?
            else {
                return Ok(());
            };
            if let Some((index_generation, mut ids)) = index {
                ids.retain(|id| id != node_id);
                self.write_index(&ids, index_generation, &mut own.index)?;
            }
            if self.config.conditional_deletes && !stored.names_epochs() {
                self.store.delete(&key, released_at)?;
            }
        }
        own.generation = ABSENT_GENERATION;
        own.enrolled = false;
        let mut own_lease = lock(&self.own_lease);
        if own_lease.as_ref().is_some_and(|l| l.node_id == node_id) {
            *own_lease = None;
            self.own_expires.store(0, Ordering::Release);
        }
        Ok(())
    }

    /// Every node on the members index, live or not: one read.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Blob`] when the store fails; [`ClusterError::Format`]
    /// for an index that does not parse.
    pub fn enrolled_ids(&self) -> Result<Vec<String>, ClusterError> {
        let mut own = lock(&self.own);
        Ok(self
            .read_index(&mut own.index)?
            .map(|(_, ids)| ids)
            // ALLOC: none.
            .unwrap_or_default())
    }

    /// This node's own lease as last written, while it is enrolled.
    pub fn own(&self) -> Option<NodeLease> {
        lock(&self.own_lease).clone()
    }
}

/// A few to a few tens of milliseconds, growing with the attempt, so
/// contending nodes do not retry in step.
fn jitter(attempt: u32) -> Duration {
    use std::hash::BuildHasher;
    let upper = 200u64.min(10u64.saturating_mul(1u64 << attempt.min(4)));
    let random = std::collections::hash_map::RandomState::new().hash_one(attempt);
    Duration::from_millis(1u64.saturating_add(random.checked_rem(upper).unwrap_or(0)))
}
#[cfg(test)]
mod tests {
    use super::jitter;
    use std::time::Duration;

    #[test]
    fn a_pause_is_random_within_a_bound_that_grows_with_the_attempt() {
        for attempt in 1..8 {
            let upper = Duration::from_millis(10 << attempt.min(4));
            let pauses: Vec<_> = (0..64).map(|_| jitter(attempt)).collect();
            assert!(
                pauses
                    .iter()
                    .all(|p| *p >= Duration::from_millis(1) && *p <= upper),
                "{pauses:?}"
            );
            assert!(pauses.iter().any(|p| *p > Duration::from_millis(1)));
        }
    }
}
