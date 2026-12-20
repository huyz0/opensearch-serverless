//! The jobs a plugin schedules, kept in registers: for each tenant one
//! register of `<id> <period>` lines, and the tenant's name in the namespace's
//! schedule registry so a scheduler finds it (docs/specs/job-framework,
//! slice 5b).
//!
//! A put writes the job set and **then** registers the tenant, as every put
//! onto a [`ScheduleRegistry`] does; the last delete asks the registry to
//! remove the tenant unless it has a job again by the time it is read.

use std::sync::Arc;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::StateStore;
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{
    FormatError, MAX_PLUGIN_JOBS_BYTES, PluginJobs, check_tenant_id, plugin_jobs_key_in,
};

use crate::error::MetaError;
use crate::schedule_registry::ScheduleRegistry;

/// How many times a job set is read and swapped before giving up.
const ATTEMPTS: u32 = 8;

/// One plugin kind's jobs, in the namespace its registry and claims use.
pub struct PluginJobStore {
    base: String,
    namespace: String,
    registry: ScheduleRegistry,
}

impl PluginJobStore {
    /// A store of `namespace` (a plain path segment) under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end in
    /// `/`, or a namespace that is not a plain path segment.
    pub fn new(store: Arc<dyn BlobStore>, base: &str, namespace: &str) -> Result<Self, MetaError> {
        plugin_jobs_key_in(base, namespace, "t")?;
        let mut registry = ScheduleRegistry::in_namespace(Arc::clone(&store), base, namespace)?;
        // A kind nobody registered a job in is one read, not 256.
        registry.mark = true;
        Ok(Self {
            // ALLOC: one copy of the base and of the namespace, once a store.
            base: base.to_owned(),
            namespace: namespace.to_owned(),
            registry,
        })
    }

    /// This store with its registers, and its registry's, in `state`
    /// instead of the plugin state installed for its blob store.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.registry = self.registry.with_state(state);
        self
    }

    /// The registry that names the tenants holding jobs and holds the claims.
    #[must_use]
    pub fn registry(&self) -> &ScheduleRegistry {
        &self.registry
    }

    /// The tenant's jobs: one read.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a damaged register or an invalid tenant;
    /// [`MetaError::Blob`].
    pub fn jobs(&self, tenant: &str) -> Result<PluginJobs, MetaError> {
        Ok(self.read(tenant)?.0)
    }

    /// The period of one job.
    ///
    /// # Errors
    ///
    /// As [`PluginJobStore::jobs`].
    pub fn get(&self, tenant: &str, id: &str) -> Result<Option<u32>, MetaError> {
        Ok(self.read(tenant)?.0.interval(id))
    }

    /// Adds the job or replaces its period, holding the tenant to
    /// `max_jobs`. A put that changes nothing is one read and writes nothing;
    /// a change is one read, one write and the registry's one read and one
    /// swap.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id or period, or a new job past
    /// `max_jobs` ([`FormatError::TooLarge`]); [`MetaError::Contended`] after
    /// eight attempts; [`MetaError::Blob`].
    pub fn put(
        &self,
        tenant: &str,
        id: &str,
        interval_s: u32,
        max_jobs: usize,
    ) -> Result<(), MetaError> {
        // The id is also a claim register's name.
        check_tenant_id(id)?;
        for _ in 0..ATTEMPTS {
            let (mut jobs, generation) = self.read(tenant)?;
            if jobs.interval(id) == Some(interval_s) {
                return Ok(());
            }
            if jobs.interval(id).is_none() && jobs.len() >= max_jobs {
                return Err(FormatError::TooLarge {
                    what: "plugin jobs",
                    limit: max_jobs as u64,
                    actual: (jobs.len() as u64).saturating_add(1),
                }
                .into());
            }
            jobs.put(id, interval_s)?;
            if self.swap(tenant, generation, &jobs)? {
                // The job is written before its tenant is named.
                return self.registry.register(tenant);
            }
        }
        Err(MetaError::Contended)
    }

    /// Forgets the job; whether it was there. The last job's removal removes
    /// the tenant from the registry unless a job came back first.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a damaged register; [`MetaError::Contended`]
    /// after eight attempts; [`MetaError::Blob`].
    pub fn delete(&self, tenant: &str, id: &str) -> Result<bool, MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut jobs, generation) = self.read(tenant)?;
            if !jobs.remove(id) {
                return Ok(false);
            }
            if self.swap(tenant, generation, &jobs)? {
                if jobs.is_empty() {
                    self.registry
                        .unregister_unless(tenant, &mut || Ok(!self.jobs(tenant)?.is_empty()))?;
                } else if self.registry.keeps_revs() {
                    self.registry.touch(tenant)?;
                }
                return Ok(true);
            }
        }
        Err(MetaError::Contended)
    }

    fn key(&self, tenant: &str) -> Result<String, MetaError> {
        Ok(plugin_jobs_key_in(&self.base, &self.namespace, tenant)?)
    }

    fn read(&self, tenant: &str) -> Result<(PluginJobs, u64), MetaError> {
        let key = self.key(tenant)?;
        // ALLOC: one tenant's job set, the most a register here holds, per read.
        let mut buf = vec![0u8; MAX_PLUGIN_JOBS_BYTES];
        match self.registry.state.read(&key, &mut buf)? {
            None => Ok((PluginJobs::new(), ABSENT_GENERATION)),
            Some(read) => Ok((
                PluginJobs::parse(buf.get(..read.len).unwrap_or_default())?,
                read.generation,
            )),
        }
    }

    fn swap(&self, tenant: &str, generation: u64, jobs: &PluginJobs) -> Result<bool, MetaError> {
        let key = self.key(tenant)?;
        let value = jobs.to_bytes();
        let outcome = if generation == ABSENT_GENERATION {
            self.registry.state.create(&key, &value)?
        } else {
            self.registry.state.swap(&key, generation, &value)?
        };
        Ok(matches!(outcome, SwapOutcome::Applied(_)))
    }
}
