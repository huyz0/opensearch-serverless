//! What pruning keeps between searches (`serverless.search.prune.keep_millis`):
//! each pruning index's descriptor, and each skipped shard's commit term and
//! digest with when its head was last seen quiet.
//!
//! A kept descriptor stands in for a read only while younger than the keep.
//! A kept digest stands in for a register read only once it is verified: a
//! register read after a quiet head at its term, at that term. A quiet head
//! can take no later publish at its term, so that register holds every
//! write the term has. A verified digest skips its shard with no request
//! while its quiet head is younger than the keep, and with a head read
//! after. A descriptor whose bytes change drops its shards' entries; a uuid
//! or shard number never stands in for the descriptor beyond the keep.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_format::PruningDigest;
use oss_reader::IndexMeta;

/// The most indexes and shards kept; at either bound all are dropped.
const KEPT_ENTRIES: usize = 4_096;

/// The most bytes of descriptors and commit registers kept, by the bytes
/// read; at the bound all are dropped.
const KEPT_BYTES: usize = 8 << 20;

/// A descriptor kept: its bytes, what they describe, and when read.
struct KeptIndex<M> {
    bytes: Vec<u8>,
    meta: Arc<M>,
    read_at: Instant,
}

/// A skipped shard's commit as last read, and its head's last quiet sight.
#[derive(Clone, Debug)]
pub(crate) struct KeptShard {
    /// The uuid of the index the commit is of.
    pub(crate) uuid: String,
    /// The commit's term.
    pub(crate) term: u64,
    /// Its digest.
    pub(crate) digest: Arc<PruningDigest>,
    /// Whether the register this came from was read after a quiet head at
    /// `term`.
    pub(crate) verified: bool,
    /// When the last read of a head at `term` with no owner and no writer
    /// started: what its freshness counts from.
    pub(crate) quiet_at: Instant,
    /// When that read finished: what a register read must start after to
    /// be verified by it.
    pub(crate) quiet_done: Instant,
    /// The bytes of the register read, for the bound.
    size: usize,
}

impl KeptShard {
    /// A commit at `term` with `digest`, of `size` bytes, whose head was
    /// read quiet by a read from `quiet_at` to `quiet_done`, verified when
    /// its register was read after a quiet head at `term`.
    pub(crate) fn new(
        uuid: &str,
        term: u64,
        digest: PruningDigest,
        verified: bool,
        (quiet_at, quiet_done): (Instant, Instant),
        size: usize,
    ) -> Self {
        Self {
            // ALLOC: one uuid a kept shard, at most KEPT_ENTRIES.
            uuid: uuid.to_owned(),
            term,
            digest: Arc::new(digest),
            verified,
            quiet_at,
            quiet_done,
            size,
        }
    }

    /// Whether its quiet head is younger than `keep`.
    pub(crate) fn quiet_within(&self, keep: Duration, now: Instant) -> bool {
        now.saturating_duration_since(self.quiet_at) < keep
    }
}

/// What pruning keeps, behind the service's lock: descriptors describing
/// an `M`.
pub(crate) struct Kept<M = IndexMeta> {
    indexes: HashMap<String, KeptIndex<M>>,
    shards: HashMap<(String, u32), KeptShard>,
    bytes: usize,
}

impl<M> Default for Kept<M> {
    fn default() -> Self {
        Self {
            indexes: HashMap::new(),
            shards: HashMap::new(),
            bytes: 0,
        }
    }
}

impl<M> Kept<M> {
    /// The descriptor of `index` and what it describes, if kept younger
    /// than `keep`.
    pub(crate) fn index(
        &self,
        index: &str,
        keep: Duration,
        now: Instant,
    ) -> Option<(Vec<u8>, Arc<M>)> {
        let kept = self.indexes.get(index)?;
        (now.saturating_duration_since(kept.read_at) < keep)
            // ALLOC: one descriptor an index judged, at most the search's index cap.
            .then(|| (kept.bytes.clone(), Arc::clone(&kept.meta)))
    }

    /// Keeps the descriptor `bytes` of `index`, read at `now`, which
    /// describes `meta`; the index's shards are dropped when the bytes
    /// differ from those kept.
    pub(crate) fn keep_index(&mut self, index: &str, bytes: &[u8], meta: &Arc<M>, now: Instant) {
        if let Some(kept) = self.indexes.get_mut(index) {
            if kept.bytes == bytes {
                kept.read_at = now;
                return;
            }
            self.bytes = self.bytes.saturating_sub(kept.bytes.len());
            self.indexes.remove(index);
            self.forget_index(index);
        }
        if bytes.len() > KEPT_BYTES {
            return;
        }
        self.make_room(bytes.len());
        self.bytes = self.bytes.saturating_add(bytes.len());
        self.indexes.insert(
            // ALLOC: one name and descriptor an index, at most KEPT_ENTRIES and KEPT_BYTES.
            index.to_owned(),
            KeptIndex {
                // ALLOC: as above.
                bytes: bytes.to_vec(),
                meta: Arc::clone(meta),
                read_at: now,
            },
        );
    }

    /// What is kept of shard `shard` of `index`.
    pub(crate) fn shard(&self, index: &str, shard: u32) -> Option<&KeptShard> {
        // ALLOC: one name a lookup, dropped at once.
        self.shards.get(&(index.to_owned(), shard))
    }

    /// When the read that saw shard `shard` of `index`'s head quiet at
    /// `term` under `uuid` started and finished, if it finished before
    /// `read_from`, the start of a register read at `term`: that sight
    /// verifies the register. A sight finished after the read started
    /// proves nothing of what it read.
    pub(crate) fn quiet_before(
        &self,
        index: &str,
        shard: u32,
        uuid: &str,
        term: u64,
        read_from: Instant,
    ) -> Option<(Instant, Instant)> {
        self.shard(index, shard)
            .filter(|k| k.uuid == uuid && k.term == term && k.quiet_done < read_from)
            .map(|k| (k.quiet_at, k.quiet_done))
    }

    /// Keeps `kept` for shard `shard` of `index`.
    pub(crate) fn keep_shard(&mut self, index: &str, shard: u32, kept: KeptShard) {
        self.forget_shard(index, shard);
        if kept.size > KEPT_BYTES {
            return;
        }
        self.make_room(kept.size);
        self.bytes = self.bytes.saturating_add(kept.size);
        // ALLOC: one name a kept shard, at most KEPT_ENTRIES.
        self.shards.insert((index.to_owned(), shard), kept);
    }

    /// Notes that shard `shard` of `index`'s head was read quiet, at `term`
    /// under `uuid`, by a read from `started` to `done`: an entry kept since
    /// at another term or uuid is left as it is.
    pub(crate) fn seen_quiet(
        &mut self,
        index: &str,
        shard: u32,
        uuid: &str,
        term: u64,
        (started, done): (Instant, Instant),
    ) {
        // ALLOC: one name a lookup, dropped at once.
        if let Some(kept) = self.shards.get_mut(&(index.to_owned(), shard))
            && kept.term == term
            && kept.uuid == uuid
        {
            kept.quiet_at = started;
            kept.quiet_done = done;
        }
    }

    /// Drops what is kept of shard `shard` of `index`.
    pub(crate) fn forget_shard(&mut self, index: &str, shard: u32) {
        // ALLOC: one name a lookup, dropped at once.
        if let Some(gone) = self.shards.remove(&(index.to_owned(), shard)) {
            self.bytes = self.bytes.saturating_sub(gone.size);
        }
    }

    /// Drops every shard kept of `index`.
    fn forget_index(&mut self, index: &str) {
        let mut freed = 0usize;
        self.shards.retain(|(name, _), kept| {
            let keep = name != index;
            if !keep {
                freed = freed.saturating_add(kept.size);
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// Drops everything when one more entry of `size` bytes would pass a
    /// bound.
    fn make_room(&mut self, size: usize) {
        let entries = self.indexes.len().max(self.shards.len());
        if entries >= KEPT_ENTRIES || self.bytes.saturating_add(size) > KEPT_BYTES {
            self.indexes.clear();
            self.shards.clear();
            self.bytes = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> Arc<()> {
        Arc::new(())
    }

    fn shard(size: usize, at: Instant) -> KeptShard {
        KeptShard::new("u", 1, PruningDigest::default(), true, (at, at), size)
    }

    #[test]
    fn a_descriptor_is_kept_only_while_younger_than_the_keep() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        kept.keep_index("i", b"d", &meta(), now);
        let keep = Duration::from_millis(10);
        assert!(kept.index("i", keep, now).is_some());
        assert!(kept.index("i", keep, now + keep).is_none());
        assert!(kept.index("i", Duration::ZERO, now).is_none());
        assert!(kept.index("j", keep, now).is_none());
    }

    #[test]
    fn changed_descriptor_bytes_drop_the_index_shards_and_same_bytes_keep_them() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        kept.keep_index("i", b"d", &meta(), now);
        kept.keep_shard("i", 0, shard(3, now));
        kept.keep_shard("j", 0, shard(3, now));
        kept.keep_index("i", b"d", &meta(), now);
        assert!(kept.shard("i", 0).is_some());
        kept.keep_index("i", b"e", &meta(), now);
        assert!(kept.shard("i", 0).is_none());
        assert!(kept.shard("j", 0).is_some());
        assert_eq!(kept.bytes, 1 + 3);
    }

    #[test]
    fn a_quiet_sight_refreshes_and_a_forgotten_shard_frees_its_bytes() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        kept.keep_shard("i", 0, shard(5, now));
        let keep = Duration::from_millis(10);
        let later = now + keep;
        assert!(
            !kept
                .shard("i", 0)
                .is_some_and(|s| s.quiet_within(keep, later))
        );
        kept.seen_quiet("i", 0, "u", 2, (later, later));
        assert!(
            !kept
                .shard("i", 0)
                .is_some_and(|s| s.quiet_within(keep, later))
        );
        kept.seen_quiet("i", 0, "v", 1, (later, later));
        assert!(
            !kept
                .shard("i", 0)
                .is_some_and(|s| s.quiet_within(keep, later))
        );
        kept.seen_quiet("i", 0, "u", 1, (now, later));
        assert!(
            !kept
                .shard("i", 0)
                .is_some_and(|s| s.quiet_within(keep, later))
        );
        kept.seen_quiet("i", 0, "u", 1, (later, later));
        assert!(
            kept.shard("i", 0)
                .is_some_and(|s| s.quiet_within(keep, later))
        );
        kept.keep_shard("i", 0, shard(2, now));
        assert_eq!(kept.bytes, 2);
        kept.forget_shard("i", 0);
        assert_eq!(kept.bytes, 0);
        assert!(kept.shard("i", 0).is_none());
    }

    #[test]
    fn everything_is_dropped_at_either_bound() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        for n in 0..u32::try_from(KEPT_ENTRIES).expect("fits") {
            kept.keep_shard("i", n, shard(1, now));
        }
        assert_eq!(kept.shards.len(), KEPT_ENTRIES);
        kept.keep_shard("i", u32::MAX, shard(1, now));
        assert_eq!(kept.shards.len(), 1);
        kept.keep_shard("j", 0, shard(KEPT_BYTES, now));
        assert_eq!(kept.shards.len(), 1);
        assert!(kept.shard("j", 0).is_some());
        kept.keep_index("k", b"x", &meta(), now);
        assert_eq!(kept.shards.len(), 0);
    }

    #[test]
    fn only_a_quiet_sight_before_the_register_read_verifies_it() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        let later = now + Duration::from_millis(5);
        kept.keep_shard("i", 0, shard(1, later));
        assert_eq!(kept.quiet_before("i", 0, "u", 1, now), None);
        assert_eq!(kept.quiet_before("i", 0, "u", 1, later), None);
        let after = later + Duration::from_millis(1);
        assert_eq!(
            kept.quiet_before("i", 0, "u", 1, after),
            Some((later, later))
        );
        assert_eq!(kept.quiet_before("i", 0, "u", 2, after), None);
        assert_eq!(kept.quiet_before("i", 0, "v", 1, after), None);
        // A read that started before the register read but ended after it.
        kept.seen_quiet("i", 0, "u", 1, (now, after));
        assert_eq!(kept.quiet_before("i", 0, "u", 1, after), None);
        // A verified entry built from that sight keeps when it finished.
        let (seen, done) = kept
            .quiet_before("i", 0, "u", 1, after + Duration::from_millis(1))
            .expect("seen before");
        let verified = KeptShard::new("u", 1, PruningDigest::default(), true, (seen, done), 1);
        kept.keep_shard("i", 0, verified);
        assert_eq!(kept.quiet_before("i", 0, "u", 1, later), None);
        assert_eq!(kept.quiet_before("i", 0, "u", 1, after), None);
    }

    #[test]
    fn an_entry_past_the_byte_bound_is_not_kept() {
        let now = Instant::now();
        let mut kept = Kept::<()>::default();
        kept.keep_shard("i", 0, shard(1, now));
        kept.keep_shard("i", 1, shard(KEPT_BYTES + 1, now));
        assert!(kept.shard("i", 1).is_none());
        assert!(kept.shard("i", 0).is_some());
        kept.keep_index("k", &vec![0; KEPT_BYTES + 1], &meta(), now);
        assert!(kept.index("k", Duration::from_secs(1), now).is_none());
        assert_eq!(kept.bytes, 1);
    }
}
