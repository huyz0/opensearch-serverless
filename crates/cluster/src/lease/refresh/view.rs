//! What refreshes keep between them: the leases last read, the digest's
//! bookkeeping, and the buffers a refresh reads through.

use std::collections::HashMap;

use oss_blob::register::ABSENT_GENERATION;
use oss_format::{MAX_LEASE_BYTES, NodeLease};

use super::listed::Listed;
use crate::lease::LeaseConfig;
use crate::lease::dead_hold::{DeadHeld, DeadLease};
use crate::lease::membership::index_bytes;

/// What refreshes keep between them, and their buffers.
pub(crate) struct View {
    /// Each member's lease as last read, while its stamp is in the future.
    pub(in crate::lease) last_read: HashMap<String, NodeLease>,
    /// When the last refresh ran, by the lease clock.
    pub(in crate::lease) refreshed_at: Option<i64>,
    /// The index's generation at the last refresh.
    pub(in crate::lease) index_generation: u64,
    /// When this node last read the digest, or wrote it.
    pub(in crate::lease) digest_read_at: Option<i64>,
    pub(in crate::lease) digest_written_at: Option<i64>,
    /// The live leases the last digest named.
    pub(in crate::lease) digest_ids: Vec<String>,
    pub(in crate::lease) lease: Vec<u8>,
    pub(in crate::lease) write: Vec<u8>,
    pub(in crate::lease) index: Vec<u8>,
    pub(in crate::lease) digest: Vec<u8>,
    /// When the S3 reads this view derives from were made, by the lease
    /// clock: this refresh's time, or a peer's less the age it reported.
    pub(in crate::lease) source_read_at: Option<i64>,
    /// The dead members naming write-log epochs, as the last refresh found them.
    pub(in crate::lease) dead: Vec<NodeLease>,
    /// Dead members naming epochs, as read, until their next read is due.
    pub(in crate::lease) dead_held: HashMap<String, DeadHeld>,
    /// Every listed dead lease not yet pruned, as the last refresh found it.
    pub(in crate::lease) expired: Vec<DeadLease>,
    /// When this node last dropped a held copy for news of a dead or
    /// revoked process, by the lease clock: a peer's view read before then
    /// may still show that process live, so it is refused.
    pub(in crate::lease) peer_views_from: i64,
    /// This refresh's listing of the leases with their values, where the
    /// store serves one.
    pub(in crate::lease) listed: Listed,
}

impl View {
    pub(in crate::lease) fn new(config: &LeaseConfig) -> Self {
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
            listed: Listed::default(),
        }
    }
}
