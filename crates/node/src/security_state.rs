//! What a node holds of the security configuration: one snapshot of the
//! five document sets, refreshed lazily when a request finds it older than
//! the interval ([ADR 0043](../../../docs/adr/0043-security-configuration-as-document-sets.md)).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, TryLockError};

use oss_blob::BlobStore;
use oss_coordinator::security::{Config, Kind, Source, StoredAudit, StoredConfig};
use oss_doc::mapping::json::parse;
use oss_format::DocKind;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_meta::{Directory, DocSet, DocSetCache, MetaError};

use crate::security_directory::DirectorySource;

/// A snapshot older than this many intervals is not used.
pub const STALE_INTERVALS: u64 = 3;

/// What one kind of document is cached up to.
const CACHE_BYTES: usize = 1 << 20;

/// The longest a failed refresh waits before the next request tries again.
const RETRY_MILLIS: u64 = 1000;

/// The time, in milliseconds since any fixed point.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The configuration cannot be read and the last good copy is too old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

struct Held {
    config: Arc<Config>,
    taken: u64,
    /// The generation counter's value before the read began.
    generation: u64,
}

struct Inner {
    retry_at: u64,
    marker: Vec<u8>,
    doc: Vec<u8>,
}

/// The name of the stored `securityconfig` in the settings set.
pub const CONFIG_DOC: &str = "config";

/// The name of the stored audit configuration in the settings set.
pub const AUDIT_DOC: &str = "audit";

/// The sixth set: the stored `securityconfig`, read with the other five
/// ([ADR 0170](../../../docs/adr/0170-stored-security-config-and-persisted-security-settings.md)).
struct Settings {
    set: DocSet,
    cache: DocSetCache,
    _reserved: Reservation,
}

/// The snapshot and what it takes to refresh it.
pub struct SecurityState {
    sets: [(Kind, DocSet, DocSetCache); 4],
    /// The internal users: flat below 1000 names, looked up by name after
    /// ([ADR 0190](../../../docs/adr/0190-sharded-security-directory-sets.md)).
    users: Arc<Directory>,
    users_cache: DocSetCache,
    users_source: std::sync::OnceLock<(Source, Reservation)>,
    budget: MemoryBudget,
    settings: Option<Settings>,
    runtime: Option<Arc<crate::security_runtime::SecurityRuntime>>,
    /// The snapshot; read by every request, written by one refresh at a time.
    held: RwLock<Option<Held>>,
    /// The refresh's buffers and back-off; held while the stores are read.
    inner: Mutex<Inner>,
    /// Moves on every change made through this node.
    generation: AtomicU64,
    /// Cache flushes asked of this node.
    flushes: AtomicU64,
    /// Per-user flushes, by a hash of the name into a fixed set of buckets.
    user_flushes: [AtomicU64; FLUSH_BUCKETS],
    interval: u64,
    admin: (String, String),
    clock: Clock,
    tenancy: crate::security_tenant::Tenancy,
    _reserved: Reservation,
}

fn doc_kind(kind: Kind) -> DocKind {
    match kind {
        Kind::Roles => DocKind::SecurityRoles,
        Kind::RolesMapping => DocKind::SecurityRolesMapping,
        Kind::InternalUsers => DocKind::SecurityInternalUsers,
        Kind::Tenants => DocKind::SecurityTenants,
        Kind::ActionGroups => DocKind::SecurityActionGroups,
    }
}

impl SecurityState {
    /// A state over the sets under `base`, refreshed when older than
    /// `interval_millis`, with `admin` (name and bcrypt hash) the static
    /// administrator. Its buffers and caches are reserved from the budget's
    /// request-body pool for the life of the state.
    ///
    /// # Errors
    ///
    /// A message when the base is refused or the pool cannot hold it.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        buffer_bytes: usize,
        interval_millis: u64,
        admin: (String, String),
        budget: &MemoryBudget,
        clock: Clock,
    ) -> Result<Self, String> {
        let reserved = budget
            .try_reserve(
                Pool::RequestBodies,
                buffer_bytes
                    .saturating_mul(2)
                    .saturating_add(CACHE_BYTES.saturating_mul(Kind::ALL.len())),
            )
            .map_err(|e| format!("security configuration memory: {e}"))?;
        let set = |kind: Kind| -> Result<(Kind, DocSet, DocSetCache), MetaError> {
            Ok((
                kind,
                DocSet::new(Arc::clone(store), base, doc_kind(kind))?,
                DocSetCache::with_budget(CACHE_BYTES),
            ))
        };
        let sets = [
            set(Kind::Roles),
            set(Kind::RolesMapping),
            set(Kind::Tenants),
            set(Kind::ActionGroups),
        ];
        let [a, b, c, d] = sets;
        let sets = [a, b, c, d].map(|s| s.map_err(|e| e.to_string()));
        let [a, b, c, d] = sets;
        let users = Directory::new(
            Arc::clone(store),
            base,
            doc_kind(Kind::InternalUsers),
            crate::security_directory::CACHE_BYTES,
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            sets: [a?, b?, c?, d?],
            users: Arc::new(users),
            users_cache: DocSetCache::with_budget(CACHE_BYTES),
            users_source: std::sync::OnceLock::new(),
            budget: budget.clone(),
            settings: None,
            runtime: None,
            held: RwLock::new(None),
            inner: Mutex::new(Inner {
                retry_at: 0,
                // ALLOC: two buffers for the life of the node, buffer_bytes each, reserved above.
                marker: vec![0u8; buffer_bytes],
                // ALLOC: see the marker buffer.
                doc: vec![0u8; buffer_bytes],
            }),
            generation: AtomicU64::new(0),
            flushes: AtomicU64::new(0),
            user_flushes: std::array::from_fn(|_| AtomicU64::new(0)),
            interval: interval_millis,
            admin,
            clock,
            tenancy: crate::security_tenant::Tenancy::default(),
            _reserved: reserved,
        })
    }

    /// Follows `tenancy`, the switches the cluster register sets.
    #[must_use]
    pub fn with_tenancy(mut self, tenancy: crate::security_tenant::Tenancy) -> Self {
        self.tenancy = tenancy;
        self
    }

    /// The tenancy switches themselves, shared with the clone returned.
    #[must_use]
    pub fn tenancy_switches(&self) -> crate::security_tenant::Tenancy {
        self.tenancy.clone()
    }

    /// The tenancy switches in force now.
    pub fn tenancy(&self) -> crate::security_tenant::View {
        self.tenancy.view()
    }

    /// Also reads the stored `securityconfig` (the `security/settings/` set)
    /// at each refresh: one more marker GET an interval while serving, none
    /// idle. Without it a node enforces only what its settings say.
    ///
    /// # Errors
    ///
    /// A message when the base is refused or the pool cannot hold the cache.
    pub fn with_stored_config(
        mut self,
        store: &Arc<dyn BlobStore>,
        base: &str,
        budget: &MemoryBudget,
    ) -> Result<Self, String> {
        let reserved = budget
            .try_reserve(Pool::RequestBodies, CACHE_BYTES)
            .map_err(|e| format!("security configuration memory: {e}"))?;
        self.settings = Some(Settings {
            set: DocSet::new(Arc::clone(store), base, DocKind::SecuritySettings)
                .map_err(|e| e.to_string())?,
            cache: DocSetCache::with_budget(CACHE_BYTES),
            _reserved: reserved,
        });
        Ok(self)
    }

    /// Follows the cluster settings the security routes read: the roles that
    /// may use the management API.
    #[must_use]
    pub fn with_runtime(mut self, runtime: Arc<crate::security_runtime::SecurityRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks the snapshot out of date: the next request reads the sets
    /// again. Called after a change made through this node.
    pub fn invalidate(&self) {
        self.users.invalidate();
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// A cache flush: [`Self::invalidate`], and every remembered login check
    /// on this node is checked again on its next use.
    pub fn flush(&self) {
        self.flushes.fetch_add(1, Ordering::SeqCst);
        self.invalidate();
    }

    /// A flush of `user`'s remembered login checks on this node, and of the
    /// few other users sharing its bucket; no configuration read follows.
    pub fn flush_user(&self, user: &str) {
        self.user_flushes[bucket(user)].fetch_add(1, Ordering::SeqCst);
    }

    /// The flushes that apply to `user`; a remembered check made under
    /// another count is not trusted. Both counts only grow, so their sum
    /// changes whenever either does.
    pub fn flushes(&self, user: &str) -> u64 {
        let all = self.flushes.load(Ordering::SeqCst);
        all.wrapping_add(self.user_flushes[bucket(user)].load(Ordering::SeqCst))
    }

    fn held(&self) -> Option<(Arc<Config>, u64, u64)> {
        self.held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|h| (Arc::clone(&h.config), h.taken, h.generation))
    }

    /// The configuration: the held copy while it is within the interval and
    /// no change made through this node is newer, else a fresh read (one
    /// marker GET a kind, and a GET for each changed document). One request
    /// reads while the others are served the held copy, unless a change
    /// through this node makes that copy wrong, when they wait for the read.
    /// A failed read keeps the last copy for three intervals only if no local
    /// mutation has invalidated it, and is retried after a second; otherwise
    /// the answer is [`Unavailable`], never a permissive default. A clock that has gone
    /// backwards since the copy was taken counts as the copy being old.
    ///
    /// # Errors
    ///
    /// [`Unavailable`].
    pub fn config(&self) -> Result<Arc<Config>, Unavailable> {
        let now = (self.clock)();
        let generation = self.generation.load(Ordering::SeqCst);
        let age = |taken: u64| now.checked_sub(taken);
        if let Some((config, taken, held_generation)) = self.held()
            && held_generation == generation
            && age(taken).is_some_and(|a| a < self.interval)
        {
            return Ok(config);
        }
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // Another request is reading. A copy still within the stale
                // bound serves unless a change made here is newer than it.
                match self.held() {
                    Some((config, taken, held_generation))
                        if held_generation == generation
                            && age(taken).is_some_and(|a| a < self.stale_after()) =>
                    {
                        return Ok(config);
                    }
                    _ => self.lock(),
                }
            }
        };
        // Whoever held the lock may have read what this request needs.
        if let Some((config, taken, held_generation)) = self.held()
            && held_generation == generation
            && age(taken).is_some_and(|a| a < self.interval)
        {
            return Ok(config);
        }
        if now >= inner.retry_at {
            match self.read(&mut inner) {
                Ok(config) => {
                    let config = Arc::new(config);
                    *self
                        .held
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Held {
                        config: Arc::clone(&config),
                        taken: now,
                        generation,
                    });
                    return Ok(config);
                }
                Err(_) => inner.retry_at = now.saturating_add(RETRY_MILLIS),
            }
        }
        match self.held() {
            Some((config, taken, held_generation))
                if held_generation == generation
                    && age(taken).is_some_and(|a| a < self.stale_after()) =>
            {
                Ok(config)
            }
            _ => Err(Unavailable),
        }
    }

    fn stale_after(&self) -> u64 {
        self.interval.saturating_mul(STALE_INTERVALS)
    }

    /// Adds the users: the flat set's documents, or once the set has moved
    /// the root read (one request) and a source that looks users up by name.
    fn read_users(
        &self,
        mut config: Config,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Config, MetaError> {
        if !self.users.is_moved() {
            match self.users.flat().snapshot(&self.users_cache, marker, doc) {
                Ok(snapshot) => {
                    for (name, bytes) in snapshot.docs() {
                        if let Ok(json) = parse(bytes) {
                            config.add(Kind::InternalUsers, name, &json);
                        }
                    }
                    return Ok(config);
                }
                Err(MetaError::Moved) => self.users.note_moved(),
                Err(e) => return Err(e),
            }
        }
        self.users.refresh(marker)?;
        if self.users_source.get().is_none() {
            let reserved = self
                .budget
                .try_reserve(
                    Pool::RequestBodies,
                    crate::security_directory::RESERVED_BYTES,
                )
                .map_err(|_| MetaError::InvalidArgument("security users memory is exhausted"))?;
            let source = DirectorySource::new(Arc::clone(&self.users), Arc::clone(&self.clock));
            let _ = self
                .users_source
                .set((Source::new(Arc::new(source)), reserved));
        }
        Ok(self
            .users_source
            .get()
            .map_or(config.clone(), |(source, _)| {
                config.with_source(source.clone())
            }))
    }

    fn read(&self, inner: &mut Inner) -> Result<Config, MetaError> {
        let Inner { marker, doc, .. } = inner;
        let mut config = Config::new().with_admin(&self.admin.0, &self.admin.1);
        config = self.read_users(config, marker, doc)?;
        for (kind, set, cache) in &self.sets {
            let snapshot = set.snapshot(cache, marker, doc)?;
            for (name, bytes) in snapshot.docs() {
                if let Ok(json) = parse(bytes) {
                    config.add(*kind, name, &json);
                }
            }
        }
        if let Some(settings) = &self.settings {
            let snapshot = settings.set.snapshot(&settings.cache, marker, doc)?;
            for (name, bytes) in snapshot.docs() {
                if name == CONFIG_DOC {
                    config = config.with_stored(StoredConfig::from_stored(bytes));
                } else if name == AUDIT_DOC {
                    config = config.with_audit(StoredAudit::from_stored(bytes));
                }
            }
        }
        if let Some(runtime) = &self.runtime {
            config = config.with_admin_roles(runtime.current().roles_enabled.clone());
        }
        Ok(config)
    }
}

/// The per-user flush buckets (a power of two, `bucket` masks by it): a flush
/// of one user also rechecks the users sharing its bucket, about one in this
/// many, and memory stays fixed.
const FLUSH_BUCKETS: usize = 64;

/// The bucket of `user`'s flushes.
fn bucket(user: &str) -> usize {
    // FNV-1a: stable, and no allocation.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in user.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    usize::from(u8::try_from(h & 63).unwrap_or(0))
}
