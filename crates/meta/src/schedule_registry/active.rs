//! Building and repairing the bitmap of active shards from scans of the shards.

use oss_blob::SwapOutcome;
use oss_format::{REGISTRY_SHARDS, registry_active_key_in};

use super::{ACTIVE_BYTES, ATTEMPTS, ScheduleRegistry};
use crate::bitmap::set_bit;
use crate::error::MetaError;

impl ScheduleRegistry {
    /// The bitmap of shards that hold a tenant, by reading every shard.
    pub(super) fn scan(
        &self,
        keep: &dyn Fn(usize) -> bool,
    ) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let mut bits = [0u8; ACTIVE_BYTES];
        for shard in (0..REGISTRY_SHARDS).filter(|s| keep(*s)) {
            if !self.tenants(shard)?.is_empty() {
                set_bit(&mut bits, shard);
            }
        }
        Ok(bits)
    }

    /// Builds the bitmap from a scan and creates it; when another node
    /// created it first, that one is merged with the scan.
    pub(super) fn seed(&self) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let scanned = self.scan(&|_| true)?;
        let key = registry_active_key_in(&self.base, &self.namespace)?;
        if matches!(
            self.store.create_register(&key, &scanned)?,
            SwapOutcome::Applied(_)
        ) {
            return Ok(scanned);
        }
        self.merge(scanned)
    }

    /// Adds the bits of a full scan that the bitmap lacks.
    pub(super) fn repair(
        &self,
        current: [u8; ACTIVE_BYTES],
        keep: &dyn Fn(usize) -> bool,
    ) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let scanned = self.scan(keep)?;
        if scanned.iter().zip(current.iter()).all(|(s, c)| s & !c == 0) {
            return Ok(current);
        }
        self.merge(scanned)
    }

    /// Ors `add` into the stored bitmap by compare-and-swap; the result.
    pub(super) fn merge(&self, add: [u8; ACTIVE_BYTES]) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let key = registry_active_key_in(&self.base, &self.namespace)?;
        for _ in 0..ATTEMPTS {
            let Some((mut bits, generation)) = self.read_active()? else {
                if matches!(
                    self.store.create_register(&key, &add)?,
                    SwapOutcome::Applied(_)
                ) {
                    return Ok(add);
                }
                continue;
            };
            let mut changed = false;
            for (b, a) in bits.iter_mut().zip(add.iter()) {
                changed |= *a & !*b != 0;
                *b |= *a;
            }
            if !changed {
                return Ok(bits);
            }
            if matches!(
                self.store.swap_register(&key, generation, &bits)?,
                SwapOutcome::Applied(_)
            ) {
                return Ok(bits);
            }
        }
        Err(MetaError::Contended)
    }
}
