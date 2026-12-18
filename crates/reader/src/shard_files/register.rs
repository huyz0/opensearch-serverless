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
    if let Some(registers) = store.registers() {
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
fn read_held(registers: &dyn StateStore, key: &str, max: usize) -> Result<Vec<u8>, ReaderError> {
    let first = REGISTER_FIRST_READ.min(max);
    for size in [first, max] {
        let room = size.saturating_sub(GENERATION_BYTES);
        // ALLOC: one register, at most `max` bytes.
        let mut out = vec![0u8; size];
        let Some(value) = out.get_mut(GENERATION_BYTES..) else {
            return Err(ReaderError::RegisterTooLarge);
        };
        match registers.read(key, value) {
            Ok(Some(read)) => {
                if let Some(head) = out.get_mut(..GENERATION_BYTES) {
                    head.copy_from_slice(&read.generation.to_be_bytes());
                }
                out.truncate(GENERATION_BYTES.saturating_add(read.len.min(room)));
                return Ok(out);
            }
            Ok(None) => return Err(ReaderError::Blob(BlobError::NotFound)),
            // A larger value than this buffer: once more with room for the most.
            Err(BlobError::InvalidArgument(_)) if size < max => {}
            Err(BlobError::InvalidArgument(_)) => {
                return Err(ReaderError::RegisterTooLarge);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(ReaderError::RegisterTooLarge)
}
