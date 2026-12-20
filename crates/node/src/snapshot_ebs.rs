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
#[derive(Clone, Debug)]
pub struct OnDisksTake {
    /// `serverless.snapshots.take.ebs.enabled`.
    pub enabled: Arc<AtomicBool>,
    /// `serverless.snapshots.take.ebs.max_upload_bytes`.
    pub max_upload_bytes: Arc<AtomicU64>,
    /// The holders' copies.
    pub peers: SnapshotPeers,
    /// How long after its marker a take that found compact blobs present
    /// looks for them again, in milliseconds; the janitor's fence makes
    /// it twice `COMPACT_FENCE_MILLIS`, and only tests change it.
    pub recheck_millis: Arc<AtomicU64>,
}

impl Default for OnDisksTake {
    fn default() -> Self {
        Self {
            enabled: Arc::default(),
            max_upload_bytes: Arc::default(),
            peers: SnapshotPeers::default(),
            recheck_millis: Arc::new(AtomicU64::new(RECHECK_MILLIS)),
        }
    }
}

/// [`oss_meta::COMPACT_RECHECK_MILLIS`], in a build that has it.
#[cfg(any(feature = "reader", feature = "writer", feature = "coordinator"))]
const RECHECK_MILLIS: u64 = oss_meta::COMPACT_RECHECK_MILLIS;
/// No take runs in a build without the metadata crate.
#[cfg(not(any(feature = "reader", feature = "writer", feature = "coordinator")))]
const RECHECK_MILLIS: u64 = 0;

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

/// After a take's captures: when it found compact blobs present, waits
/// until `recheck_millis` past its marker (`marked`), then looks for them
/// again, so a janitor that read its pins before the marker cannot have
/// deleted one the record names (docs/specs/ebs-snapshots AC-11).
#[cfg(feature = "writer")]
pub(crate) fn recheck(
    take: &OnDisksTake,
    upload: &mut oss_meta::OnDisksUpload<'_>,
    store: &dyn oss_blob::BlobStore,
    marked: std::time::Instant,
) -> Result<(), oss_rest::RestError> {
    if !upload.reused_any() {
        return Ok(());
    }
    let wait = std::time::Duration::from_millis(take.recheck_millis.load(Ordering::Relaxed));
    if let Some(left) = wait.checked_sub(marked.elapsed()) {
        std::thread::sleep(left);
    }
    upload.recheck(store).map_err(|e| refusal(&e, "recheck"))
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
