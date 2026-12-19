//! The holder's answer to a confirmation: pin, then copy what is not on
//! disk with the publish class's or the bulk class's copier
//! (docs/specs/ebs-recopy-time), or the writer's own copier over its own
//! directory (docs/specs/ebs-accept), then check the set is still kept.

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use oss_blob::copy::{
    Class, ClassPace, Extents, NoPace, RangeSource, RelayCopier, SystemClock, TwoClassPace,
};
use oss_blob::{BlobStore, ShardCopier};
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
    /// Drains' and repairs' asks, and the scrub's copies.
    pub(super) bulk: RelayCopier,
    /// The writer's copies of its own commits, read from its directory:
    /// no request and nothing sent, so not paced behind holders' asks.
    own: RelayCopier,
    /// Reaches the sources an `ebs` ask names, once the node installs it.
    pub(super) dial: OnceLock<Dial>,
    /// What copies from named sources did.
    pub(super) peer_hold: PeerHoldCounts,
    /// Where the scrub copies a bad file again from, once the node
    /// installs it (scrub_peers.rs).
    pub(super) scrub_sources: OnceLock<super::scrub_peers::ScrubSources>,
    /// What the holder classes fetched.
    pub(super) counts: holder_counts::HolderCounts,
}

impl Holders {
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
            dial: OnceLock::new(),
            scrub_sources: OnceLock::new(),
            peer_hold: PeerHoldCounts::default(),
            counts: holder_counts::HolderCounts::default(),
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
        // A copy not counted as the object store's is an `ebs` shard's: the
        // writer's own, a successor's or from named peers.
        let (set, pending) = self.pin((shard, index, !copier.1), key, shape, files)?;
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
        // A file the source does not hold is refused, never read from the
        // object store (docs/specs/ebs-accept, EA-iii design D1).
        self.answer(
            (&self.holders.own.from_source(source), false),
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
        // A shard first pinned by this copy is let go of again if it fails.
        let (started, fresh) = (std::time::Instant::now(), !self.has_pins(shard.0));
        let copied = self.answer(
            (&class.from_source(&named), false),
            shard,
            key,
            shape,
            files,
        );
        let copied = match copied {
            Err(CopyFailure::Failed) if named.expired() => Err(CopyFailure::Expired),
            Err(CopyFailure::Failed) if named.busy() => Err(CopyFailure::Busy),
            Err(CopyFailure::Failed) if named.exhausted() => Err(CopyFailure::NoSource),
            other => other,
        };
        // An expired or busy copy is asked again: what it copied stays, so
        // the next ask copies only what is not on disk yet.
        let retried = matches!(copied, Err(CopyFailure::Expired | CopyFailure::Busy));
        if copied.is_err() && fresh && !retried {
            self.let_go_failed(shard.0, started);
        }
        copied
    }

    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure> {
        self.drop_below(shard, generation)
    }

    fn drop_set(&self, shard: &str, key: oss_cluster::pins::CommitKey) -> Result<(), CopyFailure> {
        LocalCopies::drop_set(self, shard, key)
    }

    fn begin(&self, shard: &str) {
        self.begin_answer(shard);
    }

    fn end(&self, shard: &str) {
        self.end_answer(shard);
    }
}
