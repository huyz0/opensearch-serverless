//! The `schedule.*` host operations of the plugin system, over the node's
//! blob store: a plugin registers jobs of a kind its manifest declared, and
//! the node keeps them beside a schedule registry and calls the plugin's
//! `job_run` point once per slot (docs/specs/job-framework, slice 5b;
//! [ADR 0103](../../../../docs/adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md)).
//!
//! A job belongs to the plugin that registered it, in the tenant the call
//! served. The plugin never gets a thread, a timer, the registry or the claim.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_ext::host::{HostError, Who};
use oss_ext::manifest::Schedule;
use oss_ext::schedule::{MAX_ID_BYTES, ScheduleSink};
use oss_format::{FormatError, MAX_JOB_ID_BYTES};
use oss_meta::{MetaError, PluginJobStore};

use super::registry::State;
use crate::lifecycle_bus::Bus;

/// The plugins' job stores, one for each kind a ready plugin declared.
pub struct PluginSchedules {
    store: Arc<dyn BlobStore>,
    base: String,
    bus: Bus,
    stores: Mutex<HashMap<(String, String), Arc<PluginJobStore>>>,
}

impl PluginSchedules {
    /// Stores under `base` of `store`, finding plugins through `bus`.
    #[must_use]
    pub fn new(store: Arc<dyn BlobStore>, base: &str, bus: Bus) -> Self {
        Self {
            store,
            // ALLOC: one copy of the base, once a node.
            base: base.to_owned(),
            bus,
            stores: Mutex::new(HashMap::new()),
        }
    }

    /// [`Self::new`] over borrowed handles, shared, for the node's assembly.
    #[must_use]
    pub fn for_node(store: &Arc<dyn BlobStore>, base: &str, bus: &Bus) -> Arc<Self> {
        Arc::new(Self::new(Arc::clone(store), base, bus.clone()))
    }

    /// The kind `plugin` declared, when that plugin is ready.
    fn declared(&self, plugin: &str, kind: &str) -> Option<Schedule> {
        let registry = self.bus.registry()?;
        let found = registry.plugins().iter().find(|p| p.id() == plugin)?;
        if !matches!(found.state(), State::Ready) {
            return None;
        }
        found
            .manifest()?
            .schedules()
            .iter()
            .find(|s| s.kind() == kind)
            .cloned()
    }

    /// The store of a kind, made on first use. The namespace is the plugin
    /// and the kind, both plain names.
    pub(crate) fn store(&self, plugin: &str, kind: &str) -> Option<Arc<PluginJobStore>> {
        let key = (plugin.to_owned(), kind.to_owned());
        let mut stores = self.stores.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = stores.get(&key) {
            return Some(Arc::clone(found));
        }
        let made = Arc::new(
            PluginJobStore::new(
                Arc::clone(&self.store),
                &self.base,
                &format!("p-{plugin}-{kind}"),
            )
            .ok()?,
        );
        // ALLOC: one store a declared kind, at most four a plugin.
        stores.insert(key, Arc::clone(&made));
        Some(made)
    }

    /// Every kind of every ready plugin that declared one, with the plugin.
    #[cfg(feature = "coordinator")]
    pub(crate) fn kinds(&self) -> Vec<(Arc<super::registry::Plugin>, Schedule)> {
        let Some(registry) = self.bus.registry() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for plugin in registry.plugins() {
            if !matches!(plugin.state(), State::Ready) {
                continue;
            }
            let Some(manifest) = plugin.manifest() else {
                continue;
            };
            for schedule in manifest.schedules() {
                out.push((Arc::clone(plugin), schedule.clone()));
            }
        }
        out
    }

    /// The kind's store and bounds for a call, refusing a call that serves no
    /// tenant and a kind the plugin did not declare.
    fn target(
        &self,
        who: &Who<'_>,
        kind: &str,
    ) -> Result<(Arc<PluginJobStore>, Schedule), HostError> {
        if who.tenant.is_empty() {
            return Err(HostError::Invalid);
        }
        let schedule = self.declared(who.plugin, kind).ok_or(HostError::Invalid)?;
        let store = self.store(who.plugin, kind).ok_or(HostError::Failed)?;
        Ok((store, schedule))
    }
}

fn refused(e: &MetaError) -> HostError {
    match e {
        // A tenant at its kind's limit.
        MetaError::Format(FormatError::TooLarge { .. }) => HostError::Budget,
        MetaError::Format(_) => HostError::Invalid,
        _ => HostError::Failed,
    }
}

impl ScheduleSink for PluginSchedules {
    fn put(&self, who: &Who<'_>, kind: &str, id: &str, interval_s: u32) -> Result<(), HostError> {
        let (store, schedule) = self.target(who, kind)?;
        if interval_s < schedule.min_interval_s() || id.len() > MAX_JOB_ID_BYTES.min(MAX_ID_BYTES) {
            return Err(HostError::Invalid);
        }
        let max = usize::try_from(schedule.max_jobs_per_tenant()).unwrap_or(usize::MAX);
        store
            .put(who.tenant, id, interval_s, max)
            .map_err(|e| refused(&e))
    }

    fn delete(&self, who: &Who<'_>, kind: &str, id: &str) -> Result<(), HostError> {
        let (store, _) = self.target(who, kind)?;
        store
            .delete(who.tenant, id)
            .map(|_| ())
            .map_err(|e| refused(&e))
    }

    fn get(&self, who: &Who<'_>, kind: &str, id: &str) -> Result<u32, HostError> {
        let (store, _) = self.target(who, kind)?;
        store
            .get(who.tenant, id)
            .map_err(|e| refused(&e))?
            .ok_or(HostError::Invalid)
    }
}
