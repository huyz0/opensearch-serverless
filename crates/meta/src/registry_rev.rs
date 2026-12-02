//! The per-tenant change counters of a schedule registry: a sibling register
//! of each shard (`registry/<n>.rev`) that a scheduler reads when the shard's
//! own register moved, to re-read only the tenants whose counter changed.
//!
//! The order is the protocol: a change bumps the tenant's counter **first**
//! and swaps the tenant's shard **last**, so a reader that sees the shard move
//! reads a counter that already holds the change. A writer that stops between
//! the two leaves a counter ahead of its shard (one extra re-read) and never
//! behind it.

use oss_blob::SwapOutcome;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{
    MAX_REV_BYTES, RegistryRevs, check_tenant_id, registry_rev_key_in, registry_shard_key_in,
    registry_shard_of,
};

use crate::error::MetaError;
use crate::schedule_registry::ScheduleRegistry;

/// How many times a counter is read and swapped before giving up.
const ATTEMPTS: u32 = 8;

impl ScheduleRegistry {
    /// Keeps the per-tenant counters: every registration, removal and
    /// [`ScheduleRegistry::touch`] bumps the tenant's counter before it swaps
    /// the tenant's shard. A registry without them writes none.
    #[must_use]
    pub fn with_revs(mut self) -> Self {
        self.revs = true;
        self
    }

    /// Whether this registry keeps the counters.
    #[must_use]
    pub fn keeps_revs(&self) -> bool {
        self.revs
    }

    /// Records a change to the tenant's jobs that the shard does not show (a
    /// disabled put, a schedule change): bumps the counter, then rewrites the
    /// tenant's shard unchanged so its generation moves. One counter swap and
    /// one shard swap more than the change itself.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id; [`MetaError::Contended`] after
    /// eight attempts; [`MetaError::Blob`].
    pub fn touch(&self, tenant: &str) -> Result<(), MetaError> {
        check_tenant_id(tenant)?;
        let key = registry_shard_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        self.bump_rev(tenant)?;
        for _ in 0..ATTEMPTS {
            let (shard, generation) = self.read(&key)?;
            if generation == ABSENT_GENERATION {
                // No shard names the tenant: nothing a reader would visit.
                return Ok(());
            }
            if self.swap(&key, generation, &shard)? {
                crate::change_hook::announce_change(crate::change_hook::TOPIC_SCHEDULES);
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }

    /// The counters of shard `shard` and the generation they were read at;
    /// none when the register was never written.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a shard past the count or a damaged
    /// register; [`MetaError::Blob`].
    pub fn revs(&self, shard: usize) -> Result<Option<(RegistryRevs, u64)>, MetaError> {
        let key = registry_rev_key_in(&self.base, &self.namespace, shard)?;
        // ALLOC: one register's worth, the most a `.rev` holds, per read.
        let mut buf = vec![0u8; MAX_REV_BYTES];
        Ok(match self.store.read_register(&key, &mut buf)? {
            None => None,
            Some(read) => Some((
                RegistryRevs::parse(buf.get(..read.len).unwrap_or_default())?,
                read.generation,
            )),
        })
    }

    /// Adds one to the tenant's counter when this registry keeps them: one
    /// read and one compare-and-swap.
    pub(crate) fn bump_rev(&self, tenant: &str) -> Result<(), MetaError> {
        if !self.revs {
            return Ok(());
        }
        let key = registry_rev_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        for _ in 0..ATTEMPTS {
            let (mut revs, generation) = self
                .revs(registry_shard_of(tenant))?
                .unwrap_or_else(|| (RegistryRevs::new(), ABSENT_GENERATION));
            revs.bump(tenant)?;
            let value = revs.to_bytes();
            let outcome = if generation == ABSENT_GENERATION {
                self.store.create_register(&key, &value)?
            } else {
                self.store.swap_register(&key, generation, &value)?
            };
            if matches!(outcome, SwapOutcome::Applied(_)) {
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }
}
