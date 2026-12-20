//! Where the scrub copies a bad pinned file again from (docs/specs/ebs-accept,
//! EA-v-c): a file of a shard on node disks has no object-store copy, so it
//! is copied from the holders and writer its commit names, through the same
//! named-peer source a holder's ask uses; any other file from the object
//! store, as before. The node installs the look-up (one descriptor and one
//! commit register read a bad shard, on corruption only); without it every
//! file is copied from the object store.

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use oss_blob::copy::Blob;
use oss_blob::{BlobError, BlobResult, FsStore, ShardCopier};

use super::Holders;
use super::peer_hold::NamedPeers;
use crate::local_copy::peers::{Named, named};
use crate::local_copy::{LocalCopies, ScrubStats};

/// The longest a scrub's copy from holders waits on them.
pub const SCRUB_PEER_DEADLINE: Duration = Duration::from_secs(60);

/// Where a bad file of a shard is copied again from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrubSource {
    /// The object store: the shard's index keeps its commits there.
    Store,
    /// The nodes named, other than this one: the shard is on node disks.
    Peers(Vec<String>),
    /// Not known now (the index could not be read, or is gone): copied
    /// from nowhere, tried again later.
    Unknown,
}

/// The look-up of a shard by its index name, uuid and number, as a blob
/// key spells them.
pub type ScrubSources = Box<dyn Fn((&str, &str, &str)) -> ScrubSource + Send + Sync>;

impl LocalCopies {
    /// Has the scrub copy bad files through `sources`; false when set
    /// already.
    pub fn set_scrub_sources(&self, sources: ScrubSources) -> bool {
        self.holders.scrub_sources.set(sources).is_ok()
    }
}

impl Holders {
    /// Where a bad or missing file of blob `key` is copied from: the
    /// look-up the node installed, for a blob of a shard; else, and before
    /// one is installed, the object store.
    pub(in crate::local_copy) fn scrub_source(&self, key: &str) -> ScrubSource {
        match (self.scrub_sources.get(), named(key)) {
            (Some(sources), Named::Shard(index, uuid, number)) => sources((index, uuid, number)),
            _ => ScrubSource::Store,
        }
    }

    /// Copies `blob` into `local` from `source`: the object store, or the
    /// holders it names. Copying from nowhere, or a failed copy from
    /// holders, is counted `unserved`.
    pub(in crate::local_copy) fn scrub_copy(
        &self,
        source: &ScrubSource,
        blob: &[Blob<'_>],
        (local, buf): (&FsStore, &mut [u8]),
        stats: &ScrubStats,
    ) -> BlobResult<()> {
        let ids = match source {
            ScrubSource::Store => return self.bulk.copy(blob, local, buf).map(drop),
            ScrubSource::Peers(ids) if !ids.is_empty() => ids,
            ScrubSource::Peers(_) | ScrubSource::Unknown => {
                stats.unserved.fetch_add(1, Relaxed);
                return Err(BlobError::NoHolder);
            }
        };
        let Some(dial) = self.dial.get() else {
            stats.unserved.fetch_add(1, Relaxed);
            return Err(BlobError::NoHolder);
        };
        let until = Instant::now().checked_add(SCRUB_PEER_DEADLINE);
        let peers = NamedPeers::new(ids, dial, (&self.peer_hold, until));
        let copied = self.bulk.from_source(&peers).copy(blob, local, buf);
        if copied.is_err() {
            stats.unserved.fetch_add(1, Relaxed);
        }
        copied.map(drop)
    }
}
