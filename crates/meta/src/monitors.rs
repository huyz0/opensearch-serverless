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
use oss_blob::{BlobError, BlobStore, ByteRange, SliceSource};
use oss_format::{
    MAX_MONITOR_BYTES, MAX_MONITOR_INDEX_BYTES, MonitorEntry, MonitorIndex, check_tenant_id,
    monitor_content_key, monitor_index_key,
};

use crate::doc_set::Swapped;
use crate::error::MetaError;
use crate::pit::new_id;
use crate::schedule_registry::AlertRegistry;

mod sent;
mod types;

use sent::{Changed, Sent};

pub use types::{MonitorDeleted, MonitorPut, PutGuard, PutOutcome, PutRefusal, WithWorkflows};

/// How many times a change reads the index and swaps before giving up.
const ATTEMPTS: u32 = 10;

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
        match self.store.read_register(&self.index_key, &mut buf)? {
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
            self.store.create_register(&self.index_key, value)?
        } else {
            self.store
                .swap_register(&self.index_key, generation, value)?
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
        Ok(self
            .get_with_workflows(id, body_buf)?
            .map(|(entry, len, _)| (entry, len)))
    }

    /// As [`Monitors::get`], with the entries of the workflows that name `id`
    /// as a delegate, in id order, from the same read of the index.
    ///
    /// # Errors
    ///
    /// As [`Monitors::get`].
    pub fn get_with_workflows(
        &self,
        id: &str,
        body_buf: &mut [u8],
    ) -> Result<Option<WithWorkflows>, MetaError> {
        for _ in 0..2 {
            let (index, _) = self.read()?;
            let Some(entry) = index.get(id) else {
                return Ok(None);
            };
            if let Some(len) = self.read_body(&entry.content, body_buf)? {
                // ALLOC: the entries of the workflows naming this one, at most MAX_MONITORS.
                let mut workflows: Vec<(String, MonitorEntry)> = index
                    .workflows_of(id)
                    .into_iter()
                    // ALLOC: one id and one entry a workflow, at most MAX_MONITORS.
                    .filter_map(|w| index.get(w).map(|e| (w.to_owned(), e.clone())))
                    .collect();
                workflows.sort_by_key(|(_, e)| e.seq_no);
                return Ok(Some((entry.clone(), len, workflows)));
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
        self.put_entry(id, body, (enabled, schedule, &[]), now_ms, guard)
    }

    /// As [`Monitors::put`], for a workflow when `delegates` is not empty:
    /// every delegate must be a monitor of the tenant, checked in the same
    /// swap that stores the workflow ([`PutRefusal::BadDelegate`]). A
    /// monitor's put never replaces a workflow, nor a workflow's a monitor
    /// (the id is then not found).
    ///
    /// # Errors
    ///
    /// As [`Monitors::put`]; [`MetaError::Format`] for more delegates than
    /// the index allows.
    pub fn put_entry(
        &self,
        id: &str,
        body: &[u8],
        (enabled, schedule, delegates): (bool, &str, &[String]),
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
        let outcome = self.change_index(id, guard, delegates, (&content, &mut sent), |index| {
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
                        // ALLOC: at most MAX_DELEGATES ids, once a put.
                        delegates: delegates.to_vec(),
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

    /// Removes monitor `id`, or workflow `id` when `workflow`, in one swap.
    /// A monitor that a workflow names is refused ([`MonitorDeleted::InUse`], with
    /// the workflows). A workflow deleted `with_delegates` takes its delegates
    /// with it, unless another workflow names one of them: then nothing is
    /// deleted and those delegates are returned.
    ///
    /// # Errors
    ///
    /// [`MetaError::Contended`]; [`MetaError::Format`]; [`MetaError::Blob`].
    pub fn delete_kind(
        &self,
        id: &str,
        workflow: bool,
        with_delegates: bool,
    ) -> Result<MonitorDeleted, MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut index, generation) = self.read()?;
            match index.get(id) {
                Some(e) if e.is_workflow() == workflow => {}
                _ => return Ok(MonitorDeleted::Missing),
            }
            let by = index.workflows_of(id);
            if !by.is_empty() {
                // ALLOC: the workflows' ids, at most MAX_MONITORS.
                return Ok(MonitorDeleted::InUse(
                    by.into_iter().map(str::to_owned).collect(),
                ));
            }
            let Some(old) = index.remove(id) else {
                return Ok(MonitorDeleted::Missing);
            };
            // ALLOC: the delegates removed with a workflow, at most MAX_DELEGATES.
            let mut gone = Vec::new();
            if with_delegates {
                // ALLOC: the delegates other workflows name, at most MAX_DELEGATES.
                let shared: Vec<String> = old
                    .delegates
                    .iter()
                    .filter(|d| !index.workflows_of(d).is_empty())
                    // ALLOC: one id a shared delegate, at most MAX_DELEGATES.
                    .cloned()
                    .collect();
                if !shared.is_empty() {
                    return Ok(MonitorDeleted::InUse(shared));
                }
                for d in &old.delegates {
                    if let Some(e) = index.remove(d) {
                        gone.push((d.clone(), e));
                    }
                }
            }
            index.version = index.version.saturating_add(1);
            if self.swap(&index, generation)? {
                for e in std::iter::once(&old).chain(gone.iter().map(|(_, e)| e)) {
                    if !index.shares(&e.content) {
                        self.drop_body(&e.content);
                    }
                }
                self.settle_registry(index.any_enabled(), false)?;
                return Ok(MonitorDeleted::Removed(
                    old,
                    // ALLOC: the ids of the delegates removed, at most MAX_DELEGATES.
                    gone.into_iter().map(|(d, _)| d).collect(),
                ));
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
        delegates: &[String],
        (content, sent): (&str, &mut Sent),
        mut edit: impl FnMut(&mut MonitorIndex) -> Result<Option<MonitorEntry>, MetaError>,
    ) -> Result<Changed, MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut index, generation) = self.read()?;
            if let Some(done) = sent.landed(&index, id, content) {
                return Ok(done);
            }
            let current = index.get(id);
            // A put of one kind never replaces the other: the id is not found.
            let current = current.filter(|e| e.is_workflow() == !delegates.is_empty());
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
            if delegates
                .iter()
                .any(|d| index.get(d).is_none_or(MonitorEntry::is_workflow))
            {
                return Ok(Changed::Refused(PutRefusal::BadDelegate));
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
