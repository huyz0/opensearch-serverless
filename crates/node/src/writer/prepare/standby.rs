//! A standby: the published commit of a shard about to be handed to this
//! node, restored into memory before the head changes hands, so that the
//! open after the hand-over fetches only what was published since.
//! Docs: docs/specs/placement-warm-move.

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_blob::state::StateStore;
use oss_format::{CommitManifest, ShardRef};
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_writer::takeover::{Reads, restore_value_as};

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
    /// The register's bytes at that generation: the commit's manifest.
    pub(in crate::writer) manifest: Vec<u8>,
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

/// Restores the files that the commit register of `at` (in `registers`)
/// names into a new standby, reading the register through a buffer of
/// `buffer_bytes`: one register read, then one ranged GET a blob. The
/// commit's bytes are reserved from `budget`'s open-indexes pool before any
/// is read, and at most `max_bytes` are restored.
///
/// `None` when no standby is kept for it: no commit to restore, a file of
/// unknown length, a commit past `max_bytes`, or the read or restore
/// failing; the hand-over's open then restores the whole commit.
///
/// # Errors
///
/// No memory for it in the pool: the prepare is refused.
pub(in crate::writer) fn restore_standby(
    registers: &dyn StateStore,
    store: &dyn BlobStore,
    base: &str,
    at: &ShardRef<'_>,
    buffer_bytes: usize,
    budget: (&MemoryBudget, u64),
) -> Result<Option<Standby>, String> {
    let Some(register) = read_register(registers, base, at, buffer_bytes) else {
        return Ok(None);
    };
    standby_from(
        store,
        base,
        at,
        register,
        (buffer_bytes, Reads::Spans),
        budget,
    )
}

/// The register shard `at`'s commit is named by, read through a buffer of
/// `buffer_bytes` and kept at the manifest's length: its bytes and
/// generation; `None` with no commit or a failed read.
pub(in crate::writer) fn read_register(
    registers: &dyn StateStore,
    base: &str,
    at: &ShardRef<'_>,
    buffer_bytes: usize,
) -> Option<(Vec<u8>, u64)> {
    let key = at.manifest_key(base).ok()?;
    // ALLOC: one buffer a standby restored, buffer_bytes.
    let mut buf = vec![0u8; buffer_bytes];
    let read = registers.read(&key, &mut buf).ok()??;
    buf.truncate(read.len);
    // Kept with the standby: the manifest's length, not the read buffer's.
    buf.shrink_to_fit();
    Some((buf, read.generation))
}

/// A standby of the commit `register` (its manifest's bytes and
/// generation) names, its files read from `data` as `reads` says through a
/// buffer of `buffer_bytes`; as [`restore_standby`] otherwise.
///
/// # Errors
///
/// No memory for it in the pool: the prepare is refused.
pub(in crate::writer) fn standby_from(
    data: &dyn BlobStore,
    base: &str,
    at: &ShardRef<'_>,
    (buf, generation): (Vec<u8>, u64),
    (buffer_bytes, reads): (usize, Reads),
    (budget, max_bytes): (&MemoryBudget, u64),
) -> Result<Option<Standby>, String> {
    let Ok(manifest) = CommitManifest::parse(&buf) else {
        return Ok(None);
    };
    let Ok(resolved) = at.resolve(base, &manifest) else {
        return Ok(None);
    };
    // ALLOC: one extent a file of the commit, at most manifest::MAX_FILES.
    let mut extents = Vec::with_capacity(resolved.len());
    let mut total = 0u64;
    for file in resolved {
        let Some(length) = file.length else {
            return Ok(None);
        };
        total = total.saturating_add(length);
        extents.push(Extent {
            name: file.name.into_owned(),
            key: file.key,
            offset: file.offset,
            length,
        });
    }
    let wanted = match usize::try_from(total) {
        Ok(wanted) if total <= max_bytes => wanted,
        _ => return Ok(None),
    };
    let reserved = budget
        .try_reserve(Pool::OpenIndexes, wanted)
        .map_err(|_| "no memory for a standby".to_owned())?;
    let dir = ByteBuffersDirectory::new();
    // ALLOC: one buffer a standby restored, buffer_bytes.
    let mut chunk = vec![0u8; buffer_bytes];
    let restored = restore_value_as(data, base, at, (&buf, generation), &dir, &mut chunk, reads);
    if restored.is_err() {
        return Ok(None);
    }
    Ok(Some(Standby {
        generation,
        manifest: buf,
        extents,
        dir,
        reserved,
    }))
}
