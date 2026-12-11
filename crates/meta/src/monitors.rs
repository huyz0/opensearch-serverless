//! A tenant's alerting monitors: bodies as immutable content blobs and one
//! index register that names them, with each monitor's enabled flag and
//! schedule, so a change is one compare-and-swap and a scheduler reads every
//! monitor's schedule in one request.
//!
//! A put writes the body under a new key, then swaps the index. After a put
//! of an enabled monitor [`Monitors::put`] registers the tenant in the
//! registry (always swapping its shard); after a delete or disable that
//! leaves no enabled monitor [`Monitors::delete`] and [`Monitors::put`]
//! remove it, asking the index again after the shard is read (see
//! [`AlertRegistry`]). Nothing lists.

use std::sync::Arc;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::StateStore;
use oss_blob::{BlobError, BlobStore, ByteRange, SliceSource};
use oss_format::{
    MAX_MONITOR_BYTES, MAX_MONITOR_INDEX_BYTES, MonitorEntry, MonitorIndex, check_tenant_id,
    monitor_content_key, monitor_index_key,
};

use crate::doc_set::Swapped;
use crate::error::MetaError;
use crate::pit::new_id;
use crate::schedule_registry::AlertRegistry;

/// How many times a change reads the index and swaps before giving up.
const ATTEMPTS: u32 = 10;

/// What a [`Monitors::put`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorPut {
    /// The monitor's write count: 1 for its first put.
    pub version: i64,
    /// The index's change count after the put, the monitor's `_seq_no`.
    pub seq_no: i64,
    /// Whether the id was already there.
    pub replaced: bool,
}

/// What a put requires of the id's current entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutGuard {
    /// Nothing: a new id or a replacement.
    Any,
    /// The id must not exist.
    Absent,
    /// The id must exist, and its `_seq_no` must be `if_seq_no` when given.
    Exists {
        /// The `_seq_no` the caller read, if it asked for one.
        if_seq_no: Option<i64>,
    },
}

/// Why a put wrote nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutRefusal {
    /// [`PutGuard::Absent`] and the id exists.
    AlreadyExists,
    /// [`PutGuard::Exists`] and the id does not.
    NotFound,
    /// [`PutGuard::Exists`] with an `if_seq_no` the entry does not have.
    Conflict,
}

/// What a put did: it stored the monitor, or refused for its guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutOutcome {
    /// The monitor is stored.
    Stored(MonitorPut),
    /// Nothing was written.
    Refused(PutRefusal),
}

/// How a change of the index ended.
enum Changed {
    /// Swapped: the new change count, the replaced entry, and whether any
    /// monitor is enabled now.
    Done(i64, Option<MonitorEntry>, bool),
    Refused(PutRefusal),
}

/// What a put's swaps may have done unseen: a swap whose answer was lost
/// may have applied.
#[derive(Default)]
struct Sent {
    /// Whether a swap naming the put's body may have applied.
    maybe_named: bool,
    /// The entry the last such swap replaced.
    replaced: Option<MonitorEntry>,
}

impl Sent {
    /// The put as done when `index` names its body under `id`: a swap whose
    /// answer was lost applied.
    fn landed(&mut self, index: &MonitorIndex, id: &str, content: &str) -> Option<Changed> {
        let entry = index
            .get(id)
            .filter(|e| self.maybe_named && e.content == content)?;
        Some(Changed::Done(
            entry.seq_no,
            self.replaced.take(),
            index.any_enabled(),
        ))
    }
}

/// One tenant's monitors.
pub struct Monitors {
    store: Arc<dyn BlobStore>,
    base: String,
    tenant: String,
    index_key: String,
    registry: AlertRegistry,
}

impl Monitors {
    /// The monitors of `tenant` under `base` of `store`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid tenant id or base.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str, tenant: &str) -> Result<Self, MetaError> {
        check_tenant_id(tenant)?;
        Ok(Self {
            store: Arc::clone(store),
            // ALLOC: one copy of the base and tenant, once.
            base: base.to_owned(),
            tenant: tenant.to_owned(),
            index_key: monitor_index_key(base, tenant)?,
            registry: AlertRegistry::new(Arc::clone(store), base)?,
        })
    }

    /// These monitors with their index, and their registry, in `state`
    /// instead of the plugin state installed for their blob store: one store
    /// for both, as a put swaps the index and then the registry.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.registry = self.registry.with_state(state);
        self
    }

    /// The tenant's index and the generation it was read at: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn index(&self) -> Result<MonitorIndex, MetaError> {
        Ok(self.read()?.0)
    }

    fn read(&self) -> Result<(MonitorIndex, u64), MetaError> {
        // ALLOC: one index's worth, the most a register here holds, per read.
        let mut buf = vec![0u8; MAX_MONITOR_INDEX_BYTES];
        match self.registry.state.read(&self.index_key, &mut buf)? {
            None => Ok((MonitorIndex::new(0), ABSENT_GENERATION)),
            Some(read) => Ok((
                MonitorIndex::parse(buf.get(..read.len).unwrap_or_default())?,
                read.generation,
            )),
        }
    }

    fn swap(&self, index: &MonitorIndex, generation: u64) -> Result<bool, MetaError> {
        Ok(self.swap_outcome(index, generation)? == Swapped::Applied)
    }

    /// Swaps the index in; [`Swapped::Unknown`] and an `Err` may have applied.
    fn swap_outcome(&self, index: &MonitorIndex, generation: u64) -> Result<Swapped, MetaError> {
        // ALLOC: one index's worth, the most a register here holds, per swap.
        let mut buf = vec![0u8; MAX_MONITOR_INDEX_BYTES];
        let len = index.write(&mut buf)?;
        let value = buf.get(..len).unwrap_or_default();
        let outcome = if generation == ABSENT_GENERATION {
            self.registry.state.create(&self.index_key, value)?
        } else {
            self.registry
                .state
                .swap(&self.index_key, generation, value)?
        };
        Ok(outcome.into())
    }

    /// Reads a monitor's body into the front of `body_buf` and returns its
    /// entry and the body's length, or `None` for an id the tenant lacks: the
    /// index and then the body, two requests. A body the index names that is
    /// gone was replaced since; the index is read once more.
    ///
    /// # Errors
    ///
    /// [`MetaError::MissingContent`] when it is still gone;
    /// [`MetaError::Format`]; [`MetaError::Blob`] (a body that does not fit).
    pub fn get(
        &self,
        id: &str,
        body_buf: &mut [u8],
    ) -> Result<Option<(MonitorEntry, usize)>, MetaError> {
        for _ in 0..2 {
            let (index, _) = self.read()?;
            let Some(entry) = index.get(id) else {
                return Ok(None);
            };
            if let Some(len) = self.read_body(&entry.content, body_buf)? {
                return Ok(Some((entry.clone(), len)));
            }
        }
        // ALLOC: one id, once, on a damaged set.
        Err(MetaError::MissingContent(id.to_owned()))
    }

    /// Reads the body `entry` names into the front of `body_buf`: one
    /// request. `None` when the body is gone, which means the monitor was
    /// replaced since the index was read.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`] (a body that does not fit).
    pub fn body_of(
        &self,
        entry: &MonitorEntry,
        body_buf: &mut [u8],
    ) -> Result<Option<usize>, MetaError> {
        self.read_body(&entry.content, body_buf)
    }

    fn read_body(&self, content: &str, body_buf: &mut [u8]) -> Result<Option<usize>, MetaError> {
        let key = monitor_content_key(&self.base, &self.tenant, content)?;
        let mut scratch = [0u8; 4096];
        let mut filled = 0usize;
        let mut sink = |chunk: &[u8]| -> Result<(), BlobError> {
            let end = filled.saturating_add(chunk.len());
            let to = body_buf
                .get_mut(filled..end)
                .ok_or(BlobError::InvalidArgument(
                    "a monitor does not fit the buffer",
                ))?;
            to.copy_from_slice(chunk);
            filled = end;
            Ok(())
        };
        match self
            .store
            .get(&key, ByteRange::Full, &mut scratch, &mut sink)
        {
            Ok(_) => Ok(Some(filled)),
            Err(BlobError::NotFound) => Ok(None),
            Err(other) => Err(other.into()),
        }
    }

    /// Stores `body` as monitor `id` with its schedule, as `guard` allows
    /// ([`PutOutcome::Refused`] writes nothing), and registers the tenant when the monitor
    /// is enabled. The body first under a new key, one swap of the index
    /// naming it, then the registry's swap; the replaced body goes last. A put that
    /// leaves the tenant with no enabled monitor runs the registry's removal.
    ///
    /// # Errors
    ///
    /// [`MetaError::InvalidArgument`] for a body over [`MAX_MONITOR_BYTES`];
    /// [`MetaError::Format`] for an invalid id or schedule, a full index or a
    /// full registry shard; [`MetaError::Contended`]; [`MetaError::Blob`].
    pub fn put(
        &self,
        id: &str,
        body: &[u8],
        enabled: bool,
        schedule: &str,
        now_ms: i64,
        guard: PutGuard,
    ) -> Result<PutOutcome, MetaError> {
        if body.len() > MAX_MONITOR_BYTES {
            return Err(MetaError::InvalidArgument(
                "a monitor is over its size bound",
            ));
        }
        let content = new_id()?;
        self.write_body(&content, body)?;
        let mut sent = Sent::default();
        let outcome = self.change_index(id, guard, &content, &mut sent, |index| {
            let seq_no = index.version.saturating_add(1);
            let version = index.get(id).map_or(1, |old| old.version.saturating_add(1));
            index
                .insert(
                    id,
                    MonitorEntry {
                        // ALLOC: one blob key, once a put.
                        content: content.clone(),
                        enabled,
                        // ALLOC: one schedule, at most MAX_SCHEDULE_BYTES, once a put.
                        schedule: schedule.to_owned(),
                        updated_ms: now_ms,
                        version,
                        seq_no,
                    },
                )
                .map_err(MetaError::from)
        });
        let outcome = match outcome {
            Err(e) if sent.maybe_named => {
                // A swap whose answer was lost may have applied: the index,
                // read again, tells; a failed read keeps the body.
                match self.read() {
                    Ok((index, _)) => sent.landed(&index, id, &content).ok_or(e),
                    Err(_) => return Err(e),
                }
            }
            other => other,
        };
        let (seq_no, replaced, any_enabled) = match outcome {
            Ok(Changed::Done(seq_no, replaced, any_enabled)) => (seq_no, replaced, any_enabled),
            Ok(Changed::Refused(why)) => {
                self.drop_body(&content);
                return Ok(PutOutcome::Refused(why));
            }
            Err(e) => {
                self.drop_body(&content);
                return Err(e);
            }
        };
        if let Some(old) = &replaced
            && old.content != content
        {
            // A put always writes a body under a new key, so no entry reads
            // the replaced one.
            self.drop_body(&old.content);
        }
        self.settle_registry(enabled || any_enabled, enabled)?;
        Ok(PutOutcome::Stored(MonitorPut {
            version: replaced
                .as_ref()
                .map_or(1, |old| old.version.saturating_add(1)),
            seq_no,
            replaced: replaced.is_some(),
        }))
    }

    /// Removes monitor `id`: one swap of the index, then its body, then the
    /// registry's removal when no enabled monitor is left. Returns the entry
    /// it removed, `None` for an id the tenant lacks.
    ///
    /// # Errors
    ///
    /// [`MetaError::Contended`]; [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn delete(&self, id: &str) -> Result<Option<MonitorEntry>, MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut index, generation) = self.read()?;
            let Some(old) = index.remove(id) else {
                return Ok(None);
            };
            index.version = index.version.saturating_add(1);
            if self.swap(&index, generation)? {
                if !index.shares(&old.content) {
                    self.drop_body(&old.content);
                }
                self.settle_registry(index.any_enabled(), false)?;
                return Ok(Some(old));
            }
        }
        Err(MetaError::Contended)
    }

    /// Runs the registry's half of a change: a tenant with an enabled monitor
    /// is registered (`register` says this change enabled one, so the shard
    /// swap is made); one without is removed unless the index, asked after
    /// the shard is read, shows one.
    fn settle_registry(&self, has_enabled: bool, register: bool) -> Result<(), MetaError> {
        if register {
            return self.registry.register(&self.tenant);
        }
        // A change to a registered tenant's monitors is read at the next
        // refresh; tell the process so it can hurry the others.
        crate::change_hook::announce_change_in(
            &self.registry.store,
            crate::change_hook::TOPIC_SCHEDULES,
        );
        if has_enabled {
            // The shard does not show this change; with counters on it moves.
            return if self.registry.keeps_revs() {
                self.registry.touch(&self.tenant)
            } else {
                Ok(())
            };
        }
        self.registry
            .unregister_unless(&self.tenant, &mut || Ok(self.index()?.any_enabled()))
            .map(|_| ())
    }

    fn change_index(
        &self,
        id: &str,
        guard: PutGuard,
        content: &str,
        sent: &mut Sent,
        mut edit: impl FnMut(&mut MonitorIndex) -> Result<Option<MonitorEntry>, MetaError>,
    ) -> Result<Changed, MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut index, generation) = self.read()?;
            if let Some(done) = sent.landed(&index, id, content) {
                return Ok(done);
            }
            let current = index.get(id);
            let refusal = match (guard, current) {
                (PutGuard::Absent, Some(_)) => Some(PutRefusal::AlreadyExists),
                (PutGuard::Exists { .. }, None) => Some(PutRefusal::NotFound),
                (
                    PutGuard::Exists {
                        if_seq_no: Some(want),
                    },
                    Some(e),
                ) if e.seq_no != want => Some(PutRefusal::Conflict),
                _ => None,
            };
            if let Some(why) = refusal {
                return Ok(Changed::Refused(why));
            }
            sent.replaced = edit(&mut index)?;
            index.version = index.version.saturating_add(1);
            let swapped = self
                .swap_outcome(&index, generation)
                .inspect_err(|_| sent.maybe_named = true)?;
            match swapped {
                Swapped::Applied => {
                    let replaced = sent.replaced.take();
                    return Ok(Changed::Done(index.version, replaced, index.any_enabled()));
                }
                Swapped::Unknown => sent.maybe_named = true,
                Swapped::Refused => {}
            }
        }
        Err(MetaError::Contended)
    }

    fn write_body(&self, content: &str, body: &[u8]) -> Result<(), MetaError> {
        let key = monitor_content_key(&self.base, &self.tenant, content)?;
        let mut scratch = [0u8; 4096];
        self.store
            .put(&key, &mut SliceSource::new(body), &mut scratch)?;
        Ok(())
    }

    /// Deletes bytes no index names. A failure costs storage and nothing
    /// else: an unnamed blob is never read.
    fn drop_body(&self, content: &str) {
        if let Ok(key) = monitor_content_key(&self.base, &self.tenant, content) {
            let _ = self.store.delete(&key);
        }
    }
}
