//! The schedule registry: which tenants have enabled scheduled work, and each
//! item's last claimed slot. Alerting and anomaly detection each hold one,
//! apart by namespace.
//!
//! Nothing lists, so a scheduler finds the tenants to visit in 256 shard
//! registers. The two protocols that keep a monitor from dropping out of its
//! shard are here and nowhere else:
//!
//! - an enabled put writes the monitor and then calls [`ScheduleRegistry::register`],
//!   which **always** swaps its tenant's shard (adding the entry, or
//!   rewriting it unchanged so the shard's generation moves);
//! - a removal calls [`ScheduleRegistry::unregister_unless`], which reads the
//!   shard, **then** asks whether the tenant still has an enabled monitor,
//!   and swaps against the generation it read.
//!
//! If a registration's swap lands after the removal's read, the removal's
//! swap loses and it asks again; if it lands before, the monitor's write came
//! before the removal's question, which then says yes. A crash of either side
//! leaves a stale entry (one empty read a TTL) and never a missing one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{
    ALERTING_NAMESPACE, MAX_REGISTRY_SHARD_BYTES, REGISTRY_SHARDS, RegistryShard, check_tenant_id,
    decode_run_claim, encode_run_claim, registry_active_key_in, registry_in_use_key_in,
    registry_shard_key_in, registry_shard_of, run_claim_key_in,
};

use crate::bitmap::{bit, set_bit};
use crate::claim::Claim;
use crate::error::MetaError;

/// How many times a change reads a register and swaps before giving up to
/// contention: the spec's eight, with no wait here (a caller adds jitter).
const ATTEMPTS: u32 = 8;

/// The bytes of the active-shard bitmap.
pub(crate) const ACTIVE_BYTES: usize = REGISTRY_SHARDS / 8;

/// Every this many visits a reader scans all shards and adds any it finds
/// that the bitmap lacks, so a tenant an older build registered without a bit
/// is seen within this many refreshes.
const REPAIR_EVERY: u32 = 12;

/// Whether registries made from now on keep the active-shard bitmap: set once
/// at node start; off in a process that never sets it.
static ACTIVE_SHARDS_DEFAULT: AtomicBool = AtomicBool::new(false);

/// Sets whether registries made from now on keep the active-shard bitmap
/// ([`ScheduleRegistry::with_active_shards`]).
pub fn set_active_shards_default(on: bool) {
    ACTIVE_SHARDS_DEFAULT.store(on, Ordering::Relaxed);
}

/// The registry of one plugin in one deployment.
pub struct ScheduleRegistry {
    pub(crate) store: Arc<dyn BlobStore>,
    pub(crate) base: String,
    pub(crate) namespace: String,
    /// Whether changes keep the per-tenant counters.
    pub(crate) revs: bool,
    /// Whether this process saw the in-use marker, so it asks no more.
    marked: AtomicBool,
    /// Whether a first registration writes the marker: a registry whose
    /// readers ask `in_use` turns it on, any other pays nothing for it.
    pub(crate) mark: bool,
    /// The active-shard bitmap, when this registry keeps one.
    active: Option<ActiveShards>,
}

/// What a registry keeps of the bitmap of shards that held a tenant.
struct ActiveShards {
    /// Shards whose bit this process knows is set.
    known: Mutex<[bool; REGISTRY_SHARDS]>,
    /// How many visits this process made.
    visits: AtomicU32,
}

/// The alerting plugin's registry, the first of its kind.
pub type AlertRegistry = ScheduleRegistry;

impl ScheduleRegistry {
    /// The alerting registry under `base` (empty, or ending in `/`) of
    /// `store`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end
    /// in `/`.
    pub fn new(store: Arc<dyn BlobStore>, base: &str) -> Result<Self, MetaError> {
        let mut registry = Self::in_namespace(store, base, ALERTING_NAMESPACE)?;
        registry.mark = true;
        Ok(registry)
    }

    /// The registry of `namespace` (a plain path segment, `ad`) under `base`,
    /// without the in-use marker: its readers read the shards.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end
    /// in `/`, or a namespace that is not a plain path segment.
    pub fn in_namespace(
        store: Arc<dyn BlobStore>,
        base: &str,
        namespace: &str,
    ) -> Result<Self, MetaError> {
        registry_shard_key_in(base, namespace, 0)?;
        let registry = Self {
            store,
            // ALLOC: one copy of the base and of the namespace, once a registry.
            base: base.to_owned(),
            namespace: namespace.to_owned(),
            revs: crate::registry_rev::revs_default(),
            marked: AtomicBool::new(false),
            mark: false,
            active: None,
        };
        Ok(if ACTIVE_SHARDS_DEFAULT.load(Ordering::Relaxed) {
            registry.with_active_shards()
        } else {
            registry
        })
    }

    /// Keeps the bitmap of active shards: a registration sets its shard's bit
    /// before it names the tenant, and [`ScheduleRegistry::visit_shards`]
    /// answers with the shards whose bit is set, one read, where a scan of
    /// every shard is 256. The first reader or writer to find it absent builds
    /// it from one scan of the shards.
    #[must_use]
    pub fn with_active_shards(mut self) -> Self {
        self.active = Some(ActiveShards {
            known: Mutex::new([false; REGISTRY_SHARDS]),
            visits: AtomicU32::new(0),
        });
        self
    }

    /// The shards a scheduler reads to find every tenant: the active ones
    /// when the registry keeps the bitmap, otherwise all of them. One read
    /// of the bitmap, and a scan of every shard once, when it is absent, and
    /// again every 12 visits.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn visit_shards(&self) -> Result<Vec<usize>, MetaError> {
        let Some(active) = &self.active else {
            // ALLOC: at most REGISTRY_SHARDS ids, once a refresh.
            return Ok((0..REGISTRY_SHARDS).collect());
        };
        let visit = active.visits.fetch_add(1, Ordering::Relaxed);
        let bits = match self.read_active()? {
            None => self.seed()?,
            Some((bits, _)) if visit % REPAIR_EVERY == REPAIR_EVERY - 1 => self.repair(bits)?,
            Some((bits, _)) => bits,
        };
        // ALLOC: at most REGISTRY_SHARDS ids, once a refresh.
        Ok((0..REGISTRY_SHARDS).filter(|s| bit(&bits, *s)).collect())
    }

    fn read_active(&self) -> Result<Option<([u8; ACTIVE_BYTES], u64)>, MetaError> {
        let key = registry_active_key_in(&self.base, &self.namespace)?;
        let mut buf = [0u8; ACTIVE_BYTES];
        Ok(self
            .store
            .read_register(&key, &mut buf)?
            .map(|read| (buf, read.generation)))
    }

    /// The bitmap of shards that hold a tenant, by reading every shard.
    fn scan(&self) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let mut bits = [0u8; ACTIVE_BYTES];
        for shard in 0..REGISTRY_SHARDS {
            if !self.tenants(shard)?.is_empty() {
                set_bit(&mut bits, shard);
            }
        }
        Ok(bits)
    }

    /// Builds the bitmap from a scan and creates it; when another node
    /// created it first, that one is merged with the scan.
    fn seed(&self) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let scanned = self.scan()?;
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
    fn repair(&self, current: [u8; ACTIVE_BYTES]) -> Result<[u8; ACTIVE_BYTES], MetaError> {
        let scanned = self.scan()?;
        if scanned.iter().zip(current.iter()).all(|(s, c)| s & !c == 0) {
            return Ok(current);
        }
        self.merge(scanned)
    }

    /// Ors `add` into the stored bitmap by compare-and-swap; the result.
    fn merge(&self, add: [u8; ACTIVE_BYTES]) -> Result<[u8; ACTIVE_BYTES], MetaError> {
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

    /// Sets the bit of the tenant's shard before the tenant is named in it,
    /// so a reader that finds the bit clear never misses a tenant. Nothing
    /// once this process has seen the bit set.
    fn mark_active(&self, shard: usize) -> Result<(), MetaError> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        if active.known.lock().unwrap_or_else(PoisonError::into_inner)[shard] {
            return Ok(());
        }
        let mut add = [0u8; ACTIVE_BYTES];
        set_bit(&mut add, shard);
        let bits = match self.read_active()? {
            None => {
                let mut seeded = self.scan()?;
                set_bit(&mut seeded, shard);
                self.merge(seeded)?
            }
            Some((bits, _)) if bit(&bits, shard) => bits,
            Some(_) => self.merge(add)?,
        };
        let mut known = active.known.lock().unwrap_or_else(PoisonError::into_inner);
        for (s, k) in known.iter_mut().enumerate() {
            *k |= bit(&bits, s);
        }
        Ok(())
    }

    /// Whether anything was ever registered here (a registry made by
    /// [`ScheduleRegistry::new`], the alerting one, keeps the marker; one made
    /// by [`ScheduleRegistry::in_namespace`] does not, and reads absent): one read of one small
    /// register. A node that finds it absent has no shard to read, so an idle
    /// deployment costs this one request a refresh and not 256.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn in_use(&self) -> Result<bool, MetaError> {
        if self.marked.load(Ordering::Relaxed) {
            return Ok(true);
        }
        let key = registry_in_use_key_in(&self.base, &self.namespace)?;
        let found = self.store.read_register(&key, &mut [0u8; 1])?.is_some();
        if found {
            self.marked.store(true, Ordering::Relaxed);
        }
        Ok(found)
    }

    /// Writes the in-use marker unless it is there: a read, then a
    /// conditional create when it is absent; nothing once this process has
    /// seen it.
    fn mark_in_use(&self) -> Result<(), MetaError> {
        if self.in_use()? {
            return Ok(());
        }
        let key = registry_in_use_key_in(&self.base, &self.namespace)?;
        // Applied, or someone else created it first: either way it exists.
        self.store.create_register(&key, b"1")?;
        self.marked.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// The tenants a shard names: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn tenants(&self, shard: usize) -> Result<Vec<String>, MetaError> {
        let (read, _) = self.read(&registry_shard_key_in(&self.base, &self.namespace, shard)?)?;
        // ALLOC: one id each, at most MAX_REGISTRY_ENTRIES.
        Ok(read.tenants().map(str::to_owned).collect())
    }

    /// Whether the tenant is named: one request.
    ///
    /// # Errors
    ///
    /// As [`ScheduleRegistry::tenants`], and for an invalid tenant id.
    pub fn is_registered(&self, tenant: &str) -> Result<bool, MetaError> {
        check_tenant_id(tenant)?;
        let key = registry_shard_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        Ok(self.read(&key)?.0.contains(tenant))
    }

    /// Names the tenant in its shard and swaps the shard whether or not the
    /// entry was there, so a concurrent removal that read the shard earlier
    /// loses its swap. One read and one swap.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id, or for a new tenant in a full
    /// shard (a [`oss_format::FormatError::TooLarge`], nothing written);
    /// [`MetaError::Contended`] after eight attempts; [`MetaError::Blob`].
    pub fn register(&self, tenant: &str) -> Result<(), MetaError> {
        check_tenant_id(tenant)?;
        let key = registry_shard_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        // The counter moves before the shard does.
        self.bump_rev(tenant)?;
        for _ in 0..ATTEMPTS {
            self.mark_active(registry_shard_of(tenant))?;
            let (mut shard, generation) = self.read(&key)?;
            if self.mark && !shard.contains(tenant) {
                // The marker lands before the shard that names a tenant, so a
                // node that reads it absent never misses one.
                self.mark_in_use()?;
            }
            shard.insert(tenant)?;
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

    /// Removes the tenant's entry unless `has_enabled` says it still has an
    /// enabled monitor. The shard is read first and `has_enabled` asked after
    /// that read, on every attempt, so an answer is never older than the
    /// generation the swap is made against. Returns whether the entry was
    /// removed (`false` when it was kept or already absent).
    ///
    /// # Errors
    ///
    /// What `has_enabled` returns; [`MetaError::Contended`] after
    /// eight attempts; [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn unregister_unless(
        &self,
        tenant: &str,
        has_enabled: &mut dyn FnMut() -> Result<bool, MetaError>,
    ) -> Result<bool, MetaError> {
        check_tenant_id(tenant)?;
        let key = registry_shard_key_in(&self.base, &self.namespace, registry_shard_of(tenant))?;
        let mut bumped = false;
        for _ in 0..ATTEMPTS {
            let (mut shard, generation) = self.read(&key)?;
            if !shard.contains(tenant) || has_enabled()? {
                return Ok(false);
            }
            shard.remove(tenant);
            if !std::mem::replace(&mut bumped, true) {
                self.bump_rev(tenant)?;
            }
            if self.swap(&key, generation, &shard)? {
                self.prune_rev(tenant);
                return Ok(true);
            }
        }
        Err(MetaError::Contended)
    }

    /// Claims the monitor's run of `slot`: raises its claim register to
    /// `slot` by compare-and-swap from a lower value. `hint` is the
    /// generation [`Claim::generation`] of this node's last claim of the
    /// monitor: with it the swap is tried first, one request when no other
    /// node claimed since; without it, or when it is stale, the register is
    /// read first (one more).
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id or a damaged claim;
    /// [`MetaError::Contended`] after eight attempts; [`MetaError::Blob`].
    pub fn claim(
        &self,
        tenant: &str,
        monitor: &str,
        slot: u64,
        hint: Option<u64>,
    ) -> Result<Claim, MetaError> {
        self.claim_between(tenant, monitor, slot, hint, &mut || {})
    }

    /// As [`ScheduleRegistry::claim`], calling `between` after each read and
    /// before the swap that follows it: the point a test moves the register.
    ///
    /// # Errors
    ///
    /// As [`ScheduleRegistry::claim`].
    pub fn claim_between(
        &self,
        tenant: &str,
        monitor: &str,
        slot: u64,
        hint: Option<u64>,
        between: &mut dyn FnMut(),
    ) -> Result<Claim, MetaError> {
        let key = run_claim_key_in(&self.base, &self.namespace, tenant, monitor)?;
        let value = encode_run_claim(slot);
        let mut buf = [0u8; 8];
        let mut generation = hint;
        for _ in 0..ATTEMPTS {
            let from = match generation.take() {
                Some(g) => g,
                None => {
                    let (g, last) = match self.store.read_register(&key, &mut buf)? {
                        None => (ABSENT_GENERATION, None),
                        Some(read) => (
                            read.generation,
                            Some(decode_run_claim(buf.get(..read.len).unwrap_or_default())?),
                        ),
                    };
                    if last.is_some_and(|last| last >= slot) {
                        return Ok(Claim {
                            won: false,
                            generation: g,
                        });
                    }
                    between();
                    g
                }
            };
            let outcome = if from == ABSENT_GENERATION {
                self.store.create_register(&key, &value)?
            } else {
                self.store.swap_register(&key, from, &value)?
            };
            if let SwapOutcome::Applied(g) = outcome {
                return Ok(Claim {
                    won: true,
                    generation: g,
                });
            }
        }
        Err(MetaError::Contended)
    }

    pub(crate) fn read(&self, key: &str) -> Result<(RegistryShard, u64), MetaError> {
        // ALLOC: one shard's worth, the most a register here holds, per read.
        let mut buf = vec![0u8; MAX_REGISTRY_SHARD_BYTES];
        match self.store.read_register(key, &mut buf)? {
            None => Ok((RegistryShard::new(), ABSENT_GENERATION)),
            Some(read) => Ok((
                RegistryShard::parse(buf.get(..read.len).unwrap_or_default())?,
                read.generation,
            )),
        }
    }

    pub(crate) fn swap(
        &self,
        key: &str,
        generation: u64,
        shard: &RegistryShard,
    ) -> Result<bool, MetaError> {
        // ALLOC: one shard's worth, the most a register here holds, per swap.
        let mut buf = vec![0u8; MAX_REGISTRY_SHARD_BYTES];
        let len = shard.write(&mut buf)?;
        let value = buf.get(..len).unwrap_or_default();
        let outcome = if generation == ABSENT_GENERATION {
            self.store.create_register(key, value)?
        } else {
            self.store.swap_register(key, generation, value)?
        };
        Ok(matches!(outcome, SwapOutcome::Applied(_)))
    }
}
