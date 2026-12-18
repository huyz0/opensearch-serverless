//! Reading a register whole: from the object store, or from the register
//! store a [`PooledStore`] names.

use oss_blob::state::StateStore;
use oss_blob::{BlobError, BlobStore, ByteRange, PooledStore};
use oss_format::GENERATION_BYTES;

use crate::error::ReaderError;

/// A first read of a register held elsewhere: most fit, the rest read again.
const REGISTER_FIRST_READ: usize = 64 << 10;

/// Reads a whole register blob, refusing one over `max` bytes. When the
/// store names a register store, the register is read there and handed
/// back laid out as on the object store: its generation, then its value.
pub(crate) fn read_register<S: BlobStore>(
    store: &PooledStore<S>,
    key: &str,
    max: usize,
) -> Result<Vec<u8>, ReaderError> {
    read_from(store, store.registers(), key, max)
}

/// [`read_register`] of a catalog register (a descriptor): from the
/// register store the catalog is in, which may not be the shards'.
pub(crate) fn read_catalog_register<S: BlobStore>(
    store: &PooledStore<S>,
    key: &str,
    max: usize,
) -> Result<Vec<u8>, ReaderError> {
    read_from(store, store.catalog_registers(), key, max)
}

/// A whole register from `held`, else from `store`'s object store.
fn read_from<S: BlobStore>(
    store: &PooledStore<S>,
    held: Option<&std::sync::Arc<dyn StateStore>>,
    key: &str,
    max: usize,
) -> Result<Vec<u8>, ReaderError> {
    if let Some(registers) = held {
        return read_held(registers.as_ref(), key, max);
    }
    // ALLOC: one register, at most `max` bytes, checked as it fills.
    let mut out = Vec::new();
    let mut too_large = false;
    store
        .get(key, ByteRange::Full, &mut |chunk: &[u8]| {
            if out.len().saturating_add(chunk.len()) > max {
                too_large = true;
                return Err(BlobError::Stream("register too large"));
            }
            out.extend_from_slice(chunk);
            Ok(())
        })
        .map_err(|e| {
            if too_large {
                ReaderError::RegisterTooLarge
            } else {
                e.into()
            }
        })?;
    Ok(out)
}

/// [`read_register`] from a register store: a read into
/// [`REGISTER_FIRST_READ`], and one more into `max` for a larger value.
/// The answer is exactly its length, whatever the buffer was.
fn read_held(registers: &dyn StateStore, key: &str, max: usize) -> Result<Vec<u8>, ReaderError> {
    // A key the store refuses is its error, never a register too large.
    oss_blob::store::check_key(key)?;
    let first = REGISTER_FIRST_READ.min(max);
    match read_into(registers, key, first)? {
        Some(out) => Ok(out),
        None if first < max => read_into(registers, key, max)?.ok_or(ReaderError::RegisterTooLarge),
        None => Err(ReaderError::RegisterTooLarge),
    }
}

/// One read of `key` through a scratch buffer of `size` bytes, generation
/// included: the register framed as on the object store, `None` when its
/// value does not fit.
fn read_into(
    registers: &dyn StateStore,
    key: &str,
    size: usize,
) -> Result<Option<Vec<u8>>, ReaderError> {
    let room = size.saturating_sub(GENERATION_BYTES);
    // ALLOC: one scratch buffer a read, at most the reader's register bound.
    let mut scratch = vec![0u8; room];
    match registers.read(key, &mut scratch) {
        Ok(Some(read)) => {
            let value = scratch
                .get(..read.len)
                .ok_or(BlobError::Protocol("a register longer than its buffer"))?;
            // ALLOC: the register framed, exactly its length.
            let mut out = Vec::with_capacity(GENERATION_BYTES.saturating_add(value.len()));
            out.extend_from_slice(&read.generation.to_be_bytes());
            out.extend_from_slice(value);
            Ok(Some(out))
        }
        Ok(None) => Err(ReaderError::Blob(BlobError::NotFound)),
        // The key was checked: only a value larger than the buffer.
        Err(BlobError::InvalidArgument(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
