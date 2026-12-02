//! The bit helpers of the active-shard bitmap.

use crate::schedule_registry::ACTIVE_BYTES;

pub(crate) fn bit(bits: &[u8; ACTIVE_BYTES], shard: usize) -> bool {
    bits.get(shard / 8)
        .is_some_and(|b| b & (1 << (shard % 8)) != 0)
}

pub(crate) fn set_bit(bits: &mut [u8; ACTIVE_BYTES], shard: usize) {
    if let Some(b) = bits.get_mut(shard / 8) {
        *b |= 1 << (shard % 8);
    }
}
