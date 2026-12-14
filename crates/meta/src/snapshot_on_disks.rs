//! A snapshot of a shard on node disks (docs/specs/ebs-snapshots): its
//! commit names its files by `OnDisks` locations, whose blobs no object
//! holds. Before the record names them, the take makes sure each compact
//! blob the commit needs ([`layout`]) is in the bucket: a HEAD a blob, and
//! for a missing one the blob put together from the nodes that hold its
//! files (each file's footer checked) and one conditional create. The
//! record then names those files by their ranges of the compact blobs, in
//! the `Packed` form, so restore and the janitor's pins read it as any
//! shallow snapshot.

mod body;
mod export;
mod layout;

use std::fmt;

use oss_blob::CreateOutcome;
use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, BlobStore};
use oss_format::{CommitManifest, FormatError, ShardCapture, ShardRef};

use crate::error::MetaError;
use crate::snapshot_capture::DescribedIndex;
use crate::snapshot_take::SnapshotTaker;
use body::BlobBody;
pub use layout::{OnDisksBlob, blobs_of, bucketed_capture};

/// The largest blob one PUT sends: the store's single-object limit.
pub const MAX_SNAPSHOT_BLOB_BYTES: u64 = 5 << 30;
/// How long after its pins were read a janitor may delete a compact blob
/// (docs/specs/ebs-snapshots AC-11). A take that found a compact blob
/// present looks for it again [`COMPACT_RECHECK_MILLIS`] after its marker,
/// past any delete a sweep under pins read before the marker could make.
pub const COMPACT_FENCE_MILLIS: u64 = 10_000;
/// How long after its marker a take that found compact blobs present looks
/// for them again: twice [`COMPACT_FENCE_MILLIS`], so a delete sent inside
/// the fence has landed.
pub const COMPACT_RECHECK_MILLIS: u64 = COMPACT_FENCE_MILLIS.saturating_mul(2);
/// How many commits of one shard a take tries before it gives up, when the
/// nodes holding each lost it while the take read it.
pub const CAPTURE_TRIES: u32 = 3;

/// Reads ranges of blobs on node disks from the nodes named.
pub trait PeerRanges: Send + Sync {
    /// Runs `read` over a source of the copies `nodes` hold, same zone
    /// first, else in the order given; false, with `read` not run, when
    /// this node reaches none of them.
    ///
    /// # Errors
    ///
    /// What `read` answers.
    fn with_nodes(
        &self,
        nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool>;
}

/// Why a shard on node disks could not be taken.
#[derive(Debug)]
pub enum OnDisksError {
    /// The take cannot copy this shard: a blob past the single-object
    /// limit, an upload past the take's bound, files of one blob that
    /// overlap, or no node to read from.
    Unsupported(String),
    /// Every commit tried lost its holders while it was read.
    Lost(u32),
    /// A holder's bytes did not match the file's footer or length.
    Corrupt(String),
    /// The shard has no commit.
    NothingPublished(u32),
    /// A register, a HEAD or a PUT failed.
    Meta(MetaError),
}

impl fmt::Display for OnDisksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) | Self::Corrupt(why) => f.write_str(why),
            Self::Lost(shard) => write!(
                f,
                "shard {shard}'s commit was released by every node holding it while the take read it, {CAPTURE_TRIES} times"
            ),
            Self::NothingPublished(shard) => write!(
                f,
                "shard {shard} has published nothing yet, so there is no commit to freeze"
            ),
            Self::Meta(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for OnDisksError {}

impl From<FormatError> for OnDisksError {
    fn from(e: FormatError) -> Self {
        Self::Meta(MetaError::Format(e))
    }
}

/// What a take sent for the shards on node disks it took.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Uploaded {
    /// Blobs found in the bucket already.
    pub present: u64,
    /// Blobs put.
    pub put: u64,
    /// Bytes put.
    pub bytes: u64,
    /// Blobs found present that were looked for again.
    pub rechecked: u64,
}

/// The nodes a commit names as holding its files: its confirmed holders,
/// then its writer.
#[must_use]
pub fn holders_of(manifest: &CommitManifest<'_>) -> Vec<String> {
    // ALLOC: at most MAX_HOLDERS and the writer.
    let mut nodes: Vec<String> = manifest.holders.iter().map(|h| h.to_string()).collect();
    if let Some(writer) = &manifest.writer
        && !nodes.iter().any(|n| n == writer)
    {
        // ALLOC: the writer's name, once.
        nodes.push(writer.to_string());
    }
    nodes
}

/// Puts the blobs of shards on node disks in the bucket for one take.
pub struct OnDisksUpload<'a> {
    peers: &'a dyn PeerRanges,
    /// Bytes the take may still put.
    left: u64,
    /// The buffer a PUT's body is pulled through, and the one a source read
    /// streams through.
    bufs: (&'a mut [u8], &'a mut [u8]),
    sent: Uploaded,
    /// Blobs found present, with the nodes holding their files: a janitor
    /// that read its pins before the take's marker may still delete one.
    reused: Vec<(OnDisksBlob, Vec<String>)>,
}

impl<'a> OnDisksUpload<'a> {
    /// An upload reading through `peers`, putting at most `max_bytes` in
    /// all, through two buffers.
    #[must_use]
    pub fn new(
        peers: &'a dyn PeerRanges,
        max_bytes: u64,
        bufs: (&'a mut [u8], &'a mut [u8]),
    ) -> Self {
        Self {
            peers,
            left: max_bytes,
            bufs,
            sent: Uploaded::default(),
            // ALLOC: empty; grows by one entry a blob found present.
            reused: Vec::new(),
        }
    }

    /// What was found and sent so far.
    #[must_use]
    pub fn uploaded(&self) -> Uploaded {
        self.sent
    }

    /// Makes sure each of `blobs` is in `store`, reading a missing one from
    /// `nodes`. Cost: a HEAD a blob, and a PUT a missing one. Every
    /// refusal comes before the first PUT of this call.
    ///
    /// # Errors
    ///
    /// [`OnDisksError::Unsupported`] for a blob past the single-object
    /// limit, the missing bytes past what the take may still put, no node
    /// named, or none this node reaches; [`OnDisksError::Corrupt`] for bytes a file's footer does
    /// not match; [`OnDisksError::Meta`] with [`BlobError::NotFound`] or
    /// [`BlobError::NoHolder`] when no node holds a range; the store's
    /// errors.
    pub fn ensure(
        &mut self,
        store: &dyn BlobStore,
        blobs: &[OnDisksBlob],
        nodes: &[String],
    ) -> Result<(), OnDisksError> {
        // ALLOC: one flag a blob of the commit.
        let mut missing = Vec::with_capacity(blobs.len());
        let mut need = 0_u64;
        for blob in blobs {
            let len = blob.len();
            if let Some(held) = store.head(blob.key()).map_err(blob_error)? {
                present(blob, held.len)?;
                self.sent.present = self.sent.present.saturating_add(1);
                // ALLOC: one entry a blob found present, at most the take's blobs.
                self.reused.push((blob.clone(), nodes.to_vec()));
                continue;
            }
            if len > MAX_SNAPSHOT_BLOB_BYTES {
                // ALLOC: refusal path; one message.
                return Err(OnDisksError::Unsupported(format!(
                    "blob [{}] of {len} bytes is past the {MAX_SNAPSHOT_BLOB_BYTES} bytes one PUT may send",
                    blob.key()
                )));
            }
            need = need.saturating_add(len);
            missing.push(blob);
        }
        if need > self.left {
            // ALLOC: refusal path; one message.
            return Err(OnDisksError::Unsupported(format!(
                "the take would put {need} more bytes, past the {} it may still put (serverless.snapshots.take.ebs.max_upload_bytes)",
                self.left
            )));
        }
        if missing.is_empty() {
            return Ok(());
        }
        if nodes.is_empty() {
            // ALLOC: refusal path; one message.
            return Err(OnDisksError::Unsupported(
                "the commit names no node holding its files".to_owned(),
            ));
        }
        for blob in missing {
            let (put_buf, scratch) = (&mut *self.bufs.0, &mut *self.bufs.1);
            let mut outcome = None;
            let reached = self
                .peers
                .with_nodes(nodes, &mut |source| {
                    let mut body = BlobBody::new(blob, source, &mut *scratch)?;
                    outcome = Some(store.create_if_absent(blob.key(), &mut body, &mut *put_buf)?);
                    Ok(())
                })
                .map_err(blob_error)?;
            if !reached {
                // ALLOC: refusal path; one message.
                return Err(OnDisksError::Unsupported(format!(
                    "this node reaches none of the nodes holding the commit's files {nodes:?}"
                )));
            }
            let len = blob.len();
            if outcome == Some(CreateOutcome::AlreadyExists) {
                // Another take put it meanwhile: the same key holds the same
                // bytes.
                self.sent.present = self.sent.present.saturating_add(1);
                // ALLOC: one entry a blob found present, at most the take's blobs.
                self.reused.push((blob.clone(), nodes.to_vec()));
                continue;
            }
            self.left = self.left.saturating_sub(len);
            self.sent.put = self.sent.put.saturating_add(1);
            self.sent.bytes = self.sent.bytes.saturating_add(len);
        }
        Ok(())
    }
}

impl OnDisksUpload<'_> {
    /// Whether any blob was found present rather than put.
    #[must_use]
    pub fn reused_any(&self) -> bool {
        !self.reused.is_empty()
    }

    /// Looks again for each blob found present, and puts one a janitor
    /// deleted meanwhile, as [`OnDisksUpload::ensure`] does. Called at
    /// least [`COMPACT_RECHECK_MILLIS`] after the take's marker. Cost: a
    /// HEAD a blob found present, and a PUT a missing one.
    ///
    /// # Errors
    ///
    /// As [`OnDisksUpload::ensure`].
    pub fn recheck(&mut self, store: &dyn BlobStore) -> Result<(), OnDisksError> {
        let reused = std::mem::take(&mut self.reused);
        for (blob, nodes) in &reused {
            self.sent.rechecked = self.sent.rechecked.saturating_add(1);
            self.ensure(store, std::slice::from_ref(blob), nodes)?;
        }
        self.reused.clear();
        Ok(())
    }
}

/// Checks a compact blob found in the bucket: its key names its files, so
/// an object of another length is not one a take put.
fn present(blob: &OnDisksBlob, held: u64) -> Result<(), OnDisksError> {
    if held == blob.len() {
        return Ok(());
    }
    // ALLOC: refusal path; one message.
    Err(OnDisksError::Corrupt(format!(
        "blob [{}] in the bucket holds {held} bytes, not the {} its files make",
        blob.key(),
        blob.len()
    )))
}

fn blob_error(e: BlobError) -> OnDisksError {
    match e {
        // ALLOC: error path; the failure's words.
        BlobError::Corrupt(why) => OnDisksError::Corrupt(why.to_owned()),
        other => OnDisksError::Meta(MetaError::Blob(other)),
    }
}

/// Whether `e` says the nodes named no longer hold the commit. A store
/// that answers `NotFound` to a HEAD or a PUT counts too: the commit is then
/// read again, which costs a register GET and the HEADs again, no more.
fn lost(e: &OnDisksError) -> bool {
    matches!(
        e,
        OnDisksError::Meta(MetaError::Blob(BlobError::NotFound | BlobError::NoHolder))
    )
}

impl SnapshotTaker {
    /// Reads shard `shard` of an index on node disks and puts the blobs its
    /// commit names in the bucket through `upload`; a commit whose holders
    /// let it go meanwhile is read again, the newest, at most
    /// [`CAPTURE_TRIES`] times. Cost a try: the register GET, then what
    /// [`OnDisksUpload::ensure`] costs.
    ///
    /// # Errors
    ///
    /// [`OnDisksError::NothingPublished`]; [`OnDisksError::Lost`] after the
    /// last try; the upload's errors.
    pub fn capture_shard_on_disks(
        &self,
        index: &DescribedIndex,
        shard: u32,
        buf: &mut [u8],
        upload: &mut OnDisksUpload<'_>,
    ) -> Result<ShardCapture, OnDisksError> {
        let at = ShardRef {
            index: &index.name,
            uuid: &index.uuid,
            shard,
        };
        let key = at.manifest_key(&self.base)?;
        for _ in 0..CAPTURE_TRIES {
            let read = self
                .store
                .read_register(&key, buf)
                .map_err(|e| OnDisksError::Meta(MetaError::Blob(e)))?
                .ok_or(OnDisksError::NothingPublished(shard))?;
            let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
            let blobs = blobs_of(&self.base, &at, &manifest)?;
            let nodes = holders_of(&manifest);
            match upload.ensure(&*self.store, &blobs, &nodes) {
                Ok(()) => return Ok(bucketed_capture(shard, &manifest, &blobs)),
                Err(e) if lost(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Err(OnDisksError::Lost(shard))
    }
}
