//! The holder's answer to a confirmation: pin, then copy what is not on
//! disk with the publish class's or the bulk class's copier
//! (docs/specs/ebs-recopy-time), or the writer's own copier over its own
//! directory (docs/specs/ebs-accept), then check the set is still kept.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use oss_blob::copy::{
    Class, ClassPace, Extents, NoPace, RangeSource, RelayCopier, SystemClock, TwoClassPace,
};
use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, GetOutcome, ShardCopier};
use oss_cluster::pins::{CommitKey, Files};
use oss_transport::actions::copy_confirm::CopyFile;

use super::peer_hold::{Dial, NamedPeers, PeerHoldCounts};
use super::{COPY_BUFFER, held_runs, holder_counts};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::LocalCopies;

/// The holder's copiers: two classes of the holder pace, and the writer's
/// own.
pub(in crate::local_copy) struct Holders {
    /// Writers' asks.
    pub(super) publish: RelayCopier,
    /// Drains' and repairs' asks.
    bulk: RelayCopier,
    /// The writer's copies of its own commits, read from its directory:
    /// no request and nothing sent, so not paced behind holders' asks.
    own: RelayCopier,
    /// Where a writer reads what its own directory does not hold: a base
    /// it never kept (a new writer of the shard, or one kept before it kept
    /// its own copies), while the object store still holds every commit.
    bucket: Arc<dyn BlobStore>,
    /// Ranged reads the writer's own copies made of `bucket`.
    own_from_bucket: AtomicU64,
    /// Reaches the sources an `ebs` ask names, once the node installs it.
    dial: OnceLock<Dial>,
    /// What copies from named sources did.
    peer_hold: PeerHoldCounts,
    /// What the holder classes fetched.
    pub(super) counts: holder_counts::HolderCounts,
}

impl Holders {
    /// The copier of drains', repairs' and the scrub's copies.
    pub(in crate::local_copy) fn bulk(&self) -> &RelayCopier {
        &self.bulk
    }

    pub(super) fn counts(&self) -> &holder_counts::HolderCounts {
        &self.counts
    }

    /// Copiers from `source` into `extents`, each holder class a class of
    /// `pace`.
    pub(in crate::local_copy) fn new(
        source: &Arc<dyn BlobStore>,
        pace: &Arc<TwoClassPace<SystemClock>>,
        extents: &Arc<Extents>,
    ) -> Self {
        let class = |class| {
            let paced = ClassPace::new(Arc::clone(pace), class);
            // ALLOC: three copiers a node, at start.
            RelayCopier::new(Arc::clone(source), Arc::new(paced)).with_extents(Arc::clone(extents))
        };
        // ALLOC: as above.
        let own = RelayCopier::new(Arc::clone(source), Arc::new(NoPace));
        Self {
            publish: class(Class::Publish),
            bulk: class(Class::Bulk),
            own: own.with_extents(Arc::clone(extents)),
            bucket: Arc::clone(source),
            own_from_bucket: AtomicU64::new(0),
            dial: OnceLock::new(),
            peer_hold: PeerHoldCounts::default(),
            counts: holder_counts::HolderCounts::default(),
        }
    }
}

/// The writer's directory, then the object store for a range it does not
/// hold (refused before any byte is streamed).
struct OrBucket<'a> {
    first: &'a dyn RangeSource,
    bucket: &'a dyn BlobStore,
    reads: &'a AtomicU64,
}

impl RangeSource for OrBucket<'_> {
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        match self.first.get_range(key, range, buf, sink) {
            Err(BlobError::NotFound) => {
                self.reads.fetch_add(1, Ordering::Relaxed);
                self.bucket.get(key, range, buf, sink)
            }
            other => other,
        }
    }
}

impl LocalCopies {
    /// Reaches the sources an `ebs` ask names through `dial`; false when
    /// set already.
    pub fn set_hold_dial(&self, dial: Dial) -> bool {
        self.holders.dial.set(dial).is_ok()
    }

    /// What copies from named sources did.
    #[must_use]
    pub fn peer_hold(&self) -> &PeerHoldCounts {
        &self.holders.peer_hold
    }

    /// A store over the extents this node holds and nothing else: a
    /// successor writer restores an `ebs` commit it kept from holders
    /// through it, with no request to the object store.
    #[must_use]
    pub fn local_only(&self) -> oss_blob::copy::LocalOnly {
        oss_blob::copy::LocalOnly::new(Arc::clone(&self.local), Arc::clone(&self.extents))
    }

    /// Ranged reads the writer's own copies made of the object store, for
    /// files its directory did not hold.
    #[must_use]
    pub fn own_from_bucket(&self) -> u64 {
        self.holders.own_from_bucket.load(Ordering::Relaxed)
    }

    /// Pins and copies a confirmation's files with `copier`, the publish
    /// class's or the bulk class's (counted as the holder's fetches), or
    /// the writer's own.
    fn answer(
        &self,
        copier: (&dyn ShardCopier, bool),
        (shard, index): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        if self.past_flood() {
            // No GET and no pin changed (docs/specs/ebs-disk-weights).
            self.shared.refused.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::NoRoom);
        }
        // Every extent the commit's set holds: an increment's base too, so
        // a base whose copy never finished is copied now.
        let (set, pending) = self.pin((shard, index), key, shape, files)?;
        if let Some(pending) = pending
            && self.pin_files.sync(pending).is_err()
        {
            self.stale(shard);
            self.shared.failed.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::Failed);
        }
        // ALLOC: one copy buffer a confirmation in flight, bounded by the
        // threads that answer them.
        let mut buf = vec![0u8; COPY_BUFFER];
        // Touching files not on disk yet, one GET a run.
        for (run, files) in held_runs::runs(&self.not_on_disk(&set)) {
            self.copy_pinned(copier, (shard, key), (&run, &files), &mut buf)?;
        }
        if self.kept(shard, key, &set) {
            Ok(())
        } else {
            Err(CopyFailure::Busy)
        }
    }
}

impl CopyFiles for LocalCopies {
    fn copy(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.answer((&self.holders.publish, true), shard, key, shape, files)
    }

    fn copy_bulk(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.answer((&self.holders.bulk, true), shard, key, shape, files)
    }

    fn copy_from(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
        source: &dyn RangeSource,
    ) -> Result<(), CopyFailure> {
        let h = &self.holders;
        let source = OrBucket {
            first: source,
            bucket: &*h.bucket,
            reads: &h.own_from_bucket,
        };
        self.answer(
            (&h.own.from_source(&source), false),
            shard,
            key,
            shape,
            files,
        )
    }

    fn copy_peers(
        &self,
        shard: (&str, Option<&str>),
        (key, shape): (CommitKey, Files),
        files: &[CopyFile],
        (sources, bulk, until): (&[String], bool, Option<std::time::Instant>),
    ) -> Result<(), CopyFailure> {
        let h = &self.holders;
        let Some(dial) = h.dial.get() else {
            return Err(CopyFailure::NoSource);
        };
        let named = NamedPeers::new(sources, dial, (&h.peer_hold, until));
        let class = if bulk { &h.bulk } else { &h.publish };
        let copied = self.answer(
            (&class.from_source(&named), false),
            shard,
            key,
            shape,
            files,
        );
        match copied {
            Err(CopyFailure::Failed) if named.expired() => Err(CopyFailure::Expired),
            Err(CopyFailure::Failed) if named.busy() => Err(CopyFailure::Busy),
            Err(CopyFailure::Failed) if named.exhausted() => Err(CopyFailure::NoSource),
            other => other,
        }
    }

    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure> {
        self.drop_below(shard, generation)
    }

    fn begin(&self, shard: &str) {
        self.begin_answer(shard);
    }

    fn end(&self, shard: &str) {
        self.end_answer(shard);
    }
}
