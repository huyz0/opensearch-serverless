//! What a search reads before it opens its shards: each index's descriptor
//! once, and, when it judges shards, their commit registers. The open then
//! reads only what was not read ahead.

use oss_blob::{BlobError, BlobStore, PooledStore};
use oss_format::{CommitManifest, PruningDigest, Register, ShardHead, descriptor_key};

use super::{
    IndexMeta, MAX_REGISTER_BYTES, index_of, meta_of, read_catalog_register, read_register,
};
use crate::error::ReaderError;

/// A shard's commit register as read ahead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterAhead<'r> {
    /// The whole register blob, generation and value.
    Value(&'r [u8]),
    /// The register is absent: nothing was published.
    Absent,
}

/// The reads made ahead of one shard's open; a part left `None` is read by
/// the open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadAhead<'r> {
    /// The whole descriptor register of the shard's index.
    pub descriptor: Option<&'r [u8]>,
    /// The shard's commit register.
    pub register: Option<RegisterAhead<'r>>,
}

/// The descriptor register of `index` and what a search needs of it: one
/// GET. `Ok(None)` when no descriptor exists.
///
/// # Errors
///
/// A failed read, an undecodable descriptor, a tombstone, an alias, an
/// index being restored or one whose reads are blocked.
pub fn read_descriptor<S: BlobStore>(
    store: &PooledStore<S>,
    base: &str,
    index: &str,
) -> Result<Option<(Vec<u8>, IndexMeta)>, ReaderError> {
    let bytes =
        match read_catalog_register(store, &descriptor_key(base, index)?, MAX_REGISTER_BYTES) {
            Ok(bytes) => bytes,
            Err(ReaderError::Blob(BlobError::NotFound)) => return Ok(None),
            Err(e) => return Err(e),
        };
    let meta = meta_of(&index_of(&bytes)?)?;
    Ok(Some((bytes, meta)))
}

/// The key of shard `shard`'s commit register under `base`, from the
/// descriptor register `descriptor`; none for an index kept in a bucket,
/// whose commit is the bucket's.
///
/// # Errors
///
/// An undecodable descriptor, or a shard it does not have.
pub fn register_key(
    descriptor: &[u8],
    base: &str,
    shard: u32,
) -> Result<Option<String>, ReaderError> {
    let index = index_of(descriptor)?;
    if index.bucket.is_some() {
        return Ok(None);
    }
    Ok(Some(index.shard(shard)?.manifest_key(base)?))
}

/// Reads the commit register at `key`: its whole blob, or `None` when it is
/// absent. One GET.
///
/// # Errors
///
/// A failed read, or a register past [`MAX_REGISTER_BYTES`].
pub fn read_commit_register<S: BlobStore>(
    store: &PooledStore<S>,
    key: &str,
) -> Result<Option<Vec<u8>>, ReaderError> {
    match read_register(store, key, MAX_REGISTER_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(ReaderError::Blob(BlobError::NotFound)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a judgement needs of a commit register: its term and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    /// The term the commit was published at.
    pub term: u64,
    /// Its pruning digest; none for a commit written without one.
    pub digest: Option<PruningDigest>,
}

/// The term and digest of the commit register blob `register`.
///
/// # Errors
///
/// A register or manifest that does not decode.
pub fn committed(register: &[u8]) -> Result<Committed, ReaderError> {
    let manifest = CommitManifest::parse(Register::parse(register)?.value)?;
    Ok(Committed {
        term: manifest.term,
        digest: manifest.digest,
    })
}

/// Reads the head of shard `shard` of the index the descriptor register
/// `descriptor` describes, uncached: `None` when no writer ever took it.
/// One GET.
///
/// # Errors
///
/// A failed read, or a descriptor or head that does not decode.
pub fn read_shard_head<S: BlobStore>(
    store: &PooledStore<S>,
    base: &str,
    descriptor: &[u8],
    shard: u32,
) -> Result<Option<ShardHead>, ReaderError> {
    let index = index_of(descriptor)?;
    let key = oss_cluster::heads::shard_head_key(base, &index.name, shard);
    match read_register(store, &key, MAX_REGISTER_BYTES) {
        Ok(bytes) => Ok(Some(ShardHead::parse(Register::parse(&bytes)?.value)?)),
        Err(ReaderError::Blob(BlobError::NotFound)) => Ok(None),
        Err(e) => Err(e),
    }
}
