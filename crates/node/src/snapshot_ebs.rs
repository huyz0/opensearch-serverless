//! What a snapshot take of an `ebs` index needs from the rest of the node
//! (docs/specs/ebs-snapshots): the switch and the byte bound it follows
//! from the cluster register, and the source of holders' copies, set once
//! the node's local copies can dial their peers.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// What reads ranges of blobs on node disks; nothing in a build without
/// the metadata crate, which takes no snapshot.
#[cfg(any(feature = "reader", feature = "writer", feature = "coordinator"))]
type Source = Arc<dyn oss_meta::PeerRanges>;
#[cfg(not(any(feature = "reader", feature = "writer", feature = "coordinator")))]
type Source = Arc<()>;

/// The source a take reads blobs on node disks through, set once at boot
/// on a node that keeps local copies.
#[derive(Clone, Default)]
pub struct SnapshotPeers(Arc<OnceLock<Source>>);

impl fmt::Debug for SnapshotPeers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotPeers")
            .field("set", &self.0.get().is_some())
            .finish()
    }
}

#[cfg(any(feature = "reader", feature = "writer", feature = "coordinator"))]
impl SnapshotPeers {
    /// Sets the source; false when set already.
    pub fn set(&self, peers: Source) -> bool {
        self.0.set(peers).is_ok()
    }

    /// The source, once set.
    #[must_use]
    pub fn get(&self) -> Option<&Source> {
        self.0.get()
    }
}

/// The switch, the bound and the source a take of an `ebs` index reads.
#[derive(Clone, Debug, Default)]
pub struct OnDisksTake {
    /// `serverless.snapshots.take.ebs.enabled`.
    pub enabled: Arc<AtomicBool>,
    /// `serverless.snapshots.take.ebs.max_upload_bytes`.
    pub max_upload_bytes: Arc<AtomicU64>,
    /// The holders' copies.
    pub peers: SnapshotPeers,
}

impl OnDisksTake {
    /// Whether a take may name an `ebs` index now.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// The bytes one take may put now.
    #[must_use]
    pub fn max_upload_bytes(&self) -> u64 {
        self.max_upload_bytes.load(Ordering::Relaxed)
    }
}

/// The answer to a take whose `ebs` shard could not be copied.
#[cfg(feature = "writer")]
pub(crate) fn refusal(e: &oss_meta::OnDisksError, index: &str) -> oss_rest::RestError {
    use crate::route_util::refuse;
    use oss_blob::BlobError;
    use oss_meta::{MetaError, OnDisksError};
    // ALLOC: error path; the failure's words.
    let why = format!("[{index}] {e}");
    match e {
        OnDisksError::Unsupported(_) => refuse(501, "unsupported_operation_exception", why),
        OnDisksError::Lost(_) => refuse(503, "no_shard_available_action_exception", why),
        OnDisksError::Corrupt(_) => refuse(500, "corrupt_index_exception", why),
        OnDisksError::NothingPublished(_) => refuse(409, "nothing_published", why),
        OnDisksError::Meta(MetaError::Blob(BlobError::Throttled | BlobError::Busy)) => refuse(
            503,
            "no_shard_available_action_exception",
            // ALLOC: error path; the failure's words.
            format!(
                "{why}: the nodes holding the files were busy or timed out, or the store throttled; retry"
            ),
        ),
        OnDisksError::Meta(MetaError::Blob(_)) => refuse(503, "metadata_unavailable", why),
        OnDisksError::Meta(_) => refuse(500, "snapshot_failure", why),
    }
}
