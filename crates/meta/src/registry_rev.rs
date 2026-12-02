//! The per-tenant change counters of a schedule registry: a sibling register
//! of each shard (`registry/<n>.rev`) that a scheduler reads when the shard's
//! own register moved, to re-read only the tenants whose counter changed.
//!
//! The order is the protocol: a change bumps the tenant's counter **first**
//! and swaps the tenant's shard **last**, so a reader that sees the shard move
//! reads a counter that already holds the change. A writer that stops between
//! the two leaves a counter ahead of its shard (one extra re-read) and never
//! behind it.

use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::SwapOutcome;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{
    MAX_REV_BYTES, RegistryRevs, check_tenant_id, registry_rev_key_in, registry_shard_key_in,
    registry_shard_of,
};

use crate::error::MetaError;
use crate::schedule_registry::ScheduleRegistry;

/// Whether registries made from now on keep the counters: set once at node
/// start; off in a process that never sets it.
static REVS_DEFAULT: AtomicBool = AtomicBool::new(false);

/// Sets whether registries made from now on keep the per-tenant counters
/// ([`ScheduleRegistry::with_revs`]).
pub fn set_revs_default(on: bool) {
    REVS_DEFAULT.store(on, Ordering::Relaxed);
}

pub(crate) fn revs_default() -> bool {
    REVS_DEFAULT.load(Ordering::Relaxed)
}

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
    /// disabled put, a schedule change) to a tenant its shard names: bumps the
    /// counter, then rewrites the shard unchanged so its generation moves. A
    /// tenant its shard does not name is left alone.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id; [`MetaError::Contended`] after
    /// eight attempts; [`MetaError::Blob`].
    pub fn touch(&self, tenant: &str) -> Result<(), MetaError> {
        check_tenant_id(tenant)?;
        let key = registry_shard_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        let mut bumped = false;
        for _ in 0..ATTEMPTS {
            let (shard, generation) = self.read(&key)?;
            // The shard says who exists: a tenant no shard names gets no counter.
            if !shard.contains(tenant) {
                return Ok(());
            }
            if !std::mem::replace(&mut bumped, true) {
                self.bump_rev(tenant)?;
            }
            if self.swap(&key, generation, &shard)? {
                crate::change_hook::announce_change_in(
                    &self.store,
                    crate::change_hook::TOPIC_SCHEDULES,
                );
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }

    /// The tenants of shard `shard` and the generation of its register, in one
    /// read; generation 0 for a shard never written.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a shard past the count or a damaged register;
    /// [`MetaError::Blob`].
    pub fn tenants_at(&self, shard: usize) -> Result<(Vec<String>, u64), MetaError> {
        let key = registry_shard_key_in(&self.base, &self.namespace, shard)?;
        let (named, generation) = self.read(&key)?;
        // ALLOC: one id a tenant, at most MAX_REGISTRY_ENTRIES.
        Ok((named.tenants().map(str::to_owned).collect(), generation))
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
    /// read and one compare-and-swap. A tenant not yet counted starts at a
    /// value derived from the clock, so one whose counter was pruned and comes
    /// back does not repeat a counter a reader kept. A register at its bound
    /// first drops the counters of tenants its shard no longer names.
    pub(crate) fn bump_rev(&self, tenant: &str) -> Result<(), MetaError> {
        if !self.revs {
            return Ok(());
        }
        let shard = registry_shard_of(tenant);
        let key = registry_rev_key_in(&self.base, &self.namespace, shard)?;
        for _ in 0..ATTEMPTS {
            let (mut revs, generation) = self
                .revs(shard)?
                .unwrap_or_else(|| (RegistryRevs::new(), ABSENT_GENERATION));
            let start = seed();
            if revs.bump_from(tenant, start).is_err() {
                self.prune(&mut revs, shard)?;
                revs.bump_from(tenant, start)?;
            }
            if self.write_revs(&key, generation, &revs)? {
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }

    /// Drops the counter of `tenant` once its shard no longer names it; best
    /// effort, one read and one swap, and a failure leaves a counter behind
    /// that the bound prunes later.
    pub(crate) fn prune_rev(&self, tenant: &str) {
        if !self.revs {
            return;
        }
        let shard = registry_shard_of(tenant);
        let Ok(key) = registry_rev_key_in(&self.base, &self.namespace, shard) else {
            return;
        };
        let Ok(Some((mut revs, generation))) = self.revs(shard) else {
            return;
        };
        if revs.remove(tenant) {
            let _ = self.write_revs(&key, generation, &revs);
        }
    }

    fn prune(&self, revs: &mut RegistryRevs, shard: usize) -> Result<(), MetaError> {
        let key = registry_shard_key_in(&self.base, &self.namespace, shard)?;
        let (named, _) = self.read(&key)?;
        revs.retain(|id| named.contains(id));
        Ok(())
    }

    fn write_revs(
        &self,
        key: &str,
        generation: u64,
        revs: &RegistryRevs,
    ) -> Result<bool, MetaError> {
        let value = revs.to_bytes();
        let outcome = if generation == ABSENT_GENERATION {
            self.store.create_register(key, &value)?
        } else {
            self.store.swap_register(key, generation, &value)?
        };
        Ok(matches!(outcome, SwapOutcome::Applied(_)))
    }
}

/// A counter a reader cannot have kept: the clock's low bits, never zero.
fn seed() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| {
            d.subsec_nanos() ^ u32::try_from(d.as_secs() & 0xffff_ffff).unwrap_or(1)
        });
    nanos.max(1)
}
