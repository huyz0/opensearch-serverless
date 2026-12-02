//! A standby: the published commit of a shard about to be handed to this
//! node, restored into memory before the head changes hands, so that the
//! open after the hand-over fetches only what was published since.
//! Docs: docs/specs/placement-warm-move.

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_format::{CommitManifest, ShardRef};
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_writer::takeover::restore_value;

/// One file of a restored commit: its name and the blob extent it was read
/// from. Blobs are immutable, so a later manifest naming the same extent
/// names the same bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::writer) struct Extent {
    pub(in crate::writer) name: String,
    pub(in crate::writer) key: String,
    pub(in crate::writer) offset: u64,
    pub(in crate::writer) length: u64,
}

/// A commit restored into memory, holding the reservation its bytes are
/// charged to until it is dropped.
pub struct Standby {
    /// The register generation the commit was read at.
    pub(in crate::writer) generation: u64,
    /// The commit's files, as read.
    pub(in crate::writer) extents: Vec<Extent>,
    /// The restored files.
    pub(in crate::writer) dir: ByteBuffersDirectory,
    /// The bytes the files are charged to, in the open-indexes pool.
    pub(in crate::writer) reserved: Reservation,
}

impl std::fmt::Debug for Standby {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Standby")
            .field("generation", &self.generation)
            .field("files", &self.extents.len())
            .field("bytes", &self.reserved.bytes())
            .finish()
    }
}

/// Restores the commit `at`'s register names into a new standby, reading
/// the register through a buffer of `buffer_bytes`: one register GET, then
/// one ranged GET a blob. The commit's bytes are reserved from `budget`'s
/// open-indexes pool before any is read, and at most `max_bytes` are
/// restored.
///
/// # Errors
///
/// No commit to restore, a file of unknown length, a commit past
/// `max_bytes`, no memory for it, or the restore failing.
pub(in crate::writer) fn restore_standby(
    store: &dyn BlobStore,
    base: &str,
    at: &ShardRef<'_>,
    buffer_bytes: usize,
    (budget, max_bytes): (&MemoryBudget, u64),
) -> Result<Standby, String> {
    let key = at.manifest_key(base).map_err(|e| e.to_string())?;
    // ALLOC: one buffer a standby restored, buffer_bytes.
    let mut buf = vec![0u8; buffer_bytes];
    let read = store
        .read_register(&key, &mut buf)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "the shard has no published commit".to_owned())?;
    buf.truncate(read.len);
    let manifest = CommitManifest::parse(&buf).map_err(|e| e.to_string())?;
    let resolved = at.resolve(base, &manifest).map_err(|e| e.to_string())?;
    // ALLOC: one extent a file of the commit, at most manifest::MAX_FILES.
    let mut extents = Vec::with_capacity(resolved.len());
    let mut total = 0u64;
    for file in resolved {
        let length = file
            .length
            .ok_or_else(|| format!("[{}] has no recorded length", file.name))?;
        total = total.saturating_add(length);
        extents.push(Extent {
            name: file.name.into_owned(),
            key: file.key,
            offset: file.offset,
            length,
        });
    }
    if total > max_bytes {
        return Err(format!(
            "the commit is {total} bytes, past the standby bound of {max_bytes}"
        ));
    }
    let wanted = usize::try_from(total).map_err(|_| "the commit is too large".to_owned())?;
    let reserved = budget
        .try_reserve(Pool::OpenIndexes, wanted)
        .map_err(|_| "no memory for a standby".to_owned())?;
    let dir = ByteBuffersDirectory::new();
    // ALLOC: one buffer a standby restored, buffer_bytes.
    let mut chunk = vec![0u8; buffer_bytes];
    restore_value(store, base, at, &buf, read.generation, &dir, &mut chunk)
        .map_err(|e| e.to_string())?;
    Ok(Standby {
        generation: read.generation,
        extents,
        dir,
        reserved,
    })
}
