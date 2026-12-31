//! The plugin switches a running node follows: each is a flag its routes
//! read on every request, set from the cluster register at each read of it.
//!
//! Turning a plugin off answers its paths as a path nothing serves (SQL and
//! PPL answer with the plugin's own "setting is false" error, as stock does);
//! turning it on serves them again. A switch costs one atomic load a request.

pub mod settings;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_types::settings::{BoolSetting, Source};

/// The flags, shared by the routes and the thread that reads the register.
#[derive(Clone, Debug, Default)]
pub struct PluginGates {
    /// `serverless.sql.enabled`.
    pub sql: Arc<AtomicBool>,
    /// `serverless.ppl.enabled`.
    pub ppl: Arc<AtomicBool>,
    /// `serverless.ml.enabled`.
    pub ml: Arc<AtomicBool>,
    /// `serverless.async_search.enabled`.
    pub async_search: Arc<AtomicBool>,
    /// `serverless.observability.enabled`.
    pub observability: Arc<AtomicBool>,
    /// `serverless.reports.enabled`.
    pub reports: Arc<AtomicBool>,
    /// `serverless.ism.enabled`: the policy routes, the create hook and the runner.
    pub ism: Arc<AtomicBool>,
    /// `serverless.ism.action_timeout_millis`; zero until the register is read.
    pub ism_action_timeout_ms: Arc<AtomicU64>,
    /// `serverless.ad.enabled`: the detector routes and the detector loop.
    pub ad: Arc<AtomicBool>,
    /// `serverless.notifications.enabled`: the config routes and the sends
    /// alerting and ISM make.
    pub notifications: Arc<AtomicBool>,
    /// `serverless.ltr.enabled`: the feature store routes and `sltr` rescores.
    pub ltr: Arc<AtomicBool>,
    /// `serverless.knn.enabled`: `knn_vector` at create, the model and k-NN routes.
    pub knn: Arc<AtomicBool>,
    /// `serverless.nested.enabled`: `nested` objects at create.
    pub nested: Arc<AtomicBool>,
    /// `serverless.wildcard.enabled`: a new `wildcard` field at create or update.
    pub wildcard: Arc<AtomicBool>,
    /// `serverless.knn.faiss_hnsw.enabled`: a new faiss `hnsw` field at create or update.
    pub knn_faiss_hnsw: Arc<AtomicBool>,
    /// `serverless.search.pipelines.enabled`: the search pipeline routes, the
    /// pipeline a search runs and `index.search.default_pipeline`.
    pub search_pipelines: Arc<AtomicBool>,
    /// `serverless.storage.ebs.enabled`: creates of `ebs` indices.
    pub ebs: Arc<AtomicBool>,
    /// `serverless.snapshots.take.ebs.*`: snapshot takes of `ebs` indices.
    pub snapshot_ebs: crate::snapshot_ebs::OnDisksTake,
    /// `serverless.security.multitenancy.enabled`: tenants are isolated.
    pub tenancy: Arc<AtomicBool>,
    /// `serverless.security.multitenancy.private_tenant_enabled`.
    pub private_tenant: Arc<AtomicBool>,
    /// `serverless.system_indices.patterns`: the names callers may not use and snapshots refuse.
    #[cfg(feature = "writer")]
    pub system_indices: Arc<oss_coordinator::system_indices::LiveSystemIndices>,
    /// `action.auto_create_index`: which names a write may create, and the node's creator.
    #[cfg(feature = "writer")]
    pub auto_create: Arc<crate::doc_route::auto_create::AutoCreate>,
    /// The `plugins.security.*` settings the security routes follow.
    pub security: Arc<crate::security_runtime::SecurityRuntime>,
    /// `serverless.stock.*`: where reads of names this cluster does not hold go.
    #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
    pub stock_upstream: Arc<crate::plugin_proxy::divert::Upstream>,
    /// The `serverless.split.*` settings: unit splits and their size.
    #[cfg(feature = "writer")]
    pub split: crate::writer::SplitSwitch,
    /// `serverless.clusters.*`: the slot map every create here is checked against.
    #[cfg(feature = "writer")]
    pub(crate) clusters: Arc<crate::settings::clusters_live::LiveClusters>,
}

/// A route node's check of the stock cluster, as health and node stats show
/// it (ADR 0218 section 9).
pub trait StockWatch: Send + Sync {
    /// `_cluster/health`'s `serverless_warnings`, asked once an answer: a
    /// JSON object, or `None` to show nothing.
    fn warnings(&self) -> Option<String>;
    /// `_nodes/stats`'s `serverless_unlisted`: a JSON object, or `None`.
    fn stats(&self) -> Option<String>;
}

impl PluginGates {
    /// Each flag with the setting that sets it.
    fn pairs(&self) -> Vec<(&Arc<AtomicBool>, &'static BoolSetting)> {
        // ALLOC: one entry a switch, at each register read that changed it.
        #[cfg_attr(
            not(all(feature = "writer", feature = "coordinator")),
            allow(unused_mut)
        )]
        let mut all = vec![
            (&self.sql, &crate::sql_setting::SQL_ENABLED),
            (&self.ppl, &crate::sql_setting::PPL_ENABLED),
            (&self.ml, &crate::ml_setting::ML_ENABLED),
            (
                &self.async_search,
                &crate::async_search_setting::ASYNC_SEARCH_ENABLED,
            ),
            (
                &self.observability,
                &crate::observability_setting::OBSERVABILITY_ENABLED,
            ),
            (&self.reports, &crate::reports_setting::REPORTS_ENABLED),
            (&self.ism, &crate::ism_setting::ISM_ENABLED),
            (&self.ad, &crate::ad_setting::AD_ENABLED),
            (
                &self.notifications,
                &crate::notifications_setting::NOTIFICATIONS_ENABLED,
            ),
            (&self.ltr, &crate::ltr_setting::LTR_ENABLED),
            (
                &self.tenancy,
                &crate::security_setting::MULTITENANCY_ENABLED,
            ),
            (
                &self.private_tenant,
                &crate::security_setting::PRIVATE_TENANT_ENABLED,
            ),
            (
                &self.search_pipelines,
                &crate::search_pipelines_setting::SEARCH_PIPELINES_ENABLED,
            ),
            (&self.ebs, &crate::copies_setting::STORAGE_EBS_ENABLED),
            (
                &self.snapshot_ebs.enabled,
                &crate::snapshot_ebs_setting::TAKE_EBS_ENABLED,
            ),
        ];
        #[cfg(all(feature = "writer", feature = "coordinator"))]
        all.extend([
            (&self.knn, &crate::knn_setting::KNN_ENABLED),
            (&self.nested, &crate::nested_setting::NESTED_ENABLED),
            (&self.wildcard, &crate::settings::wildcard::WILDCARD_ENABLED),
            (&self.knn_faiss_hnsw, &crate::knn_setting::KNN_FAISS_HNSW),
        ]);
        all
    }

    /// Sets each flag from `held`: its value there, or its default when
    /// `held` does not set it. A value the setting refuses leaves the flag as
    /// it is, as the update that wrote it would have been refused here.
    pub fn apply(&self, held: &dyn Source) {
        for (flag, setting) in self.pairs() {
            if let Ok(on) = setting.get(held) {
                flag.store(on, Ordering::Relaxed);
            }
        }
        if let Ok(bytes) = crate::snapshot_ebs_setting::TAKE_EBS_MAX_UPLOAD_BYTES.get(held) {
            self.snapshot_ebs
                .max_upload_bytes
                .store(u64::try_from(bytes).unwrap_or(0), Ordering::Relaxed);
        }
        if let Ok(ms) = crate::ism_setting::ISM_ACTION_TIMEOUT_MS.get(held) {
            self.ism_action_timeout_ms
                .store(u64::try_from(ms).unwrap_or(0), Ordering::Relaxed);
        }
        if let Ok(on) = crate::ism_setting::ISM_CLOSE_OPEN.get(held) {
            crate::ism_setting::set_close_open_accepted(on);
        }
        if let Ok(on) = crate::ism_setting::ISM_NOOP_ACTIONS.get(held) {
            crate::ism_setting::set_noop_accepted(on);
        }
        self.security.apply(held);
        #[cfg(feature = "writer")]
        match held.value(oss_coordinator::auto_create::KEY) {
            Some(value) => self.auto_create.policy.set(value),
            None => self.auto_create.policy.reset(),
        }
        #[cfg(feature = "writer")]
        self.system_indices
            .set(crate::security_setting::SYSTEM_INDICES.get(held));
        #[cfg(feature = "coordinator")]
        if let Ok(on) = crate::settings::replicas::REPLICAS_ACCEPT.get(held) {
            oss_coordinator::indices::replicas::set_accepted(on);
        }
        #[cfg(feature = "writer")]
        self.split.apply(held);
        #[cfg(feature = "writer")]
        self.clusters.apply(held);
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        self.stock_upstream.apply(held);
    }

    /// The cluster settings register answered a read, newer or not.
    pub fn answered(&self) {
        #[cfg(feature = "writer")]
        self.clusters.answered();
    }

    /// What `_cluster/health` shows of a route node's check of the stock
    /// cluster (ADR 0218 section 9); none on a node without every role.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) fn stock_warnings(&self) -> Option<crate::health_route::Warnings> {
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        {
            Some(Arc::clone(&self.stock_upstream) as crate::health_route::Warnings)
        }
        #[cfg(not(all(feature = "reader", feature = "writer", feature = "coordinator")))]
        None
    }

    /// Sets each flag from a node's start configuration, before the register
    /// is first read.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) fn start_from(&self, config: &crate::boot::NodeConfig) {
        let plugins = &config.plugins;
        for (flag, on) in [
            (&self.knn, config.knn),
            (&self.nested, config.nested),
            (&self.knn_faiss_hnsw, true),
            (&self.wildcard, false),
            (&self.ltr, config.ltr),
            (&self.sql, config.sql),
            (&self.ppl, config.ppl),
            (&self.ism, plugins.ism),
            (&self.ad, plugins.ad),
            (&self.ml, plugins.ml),
            (&self.async_search, plugins.async_search),
            (&self.observability, plugins.observability),
            (&self.reports, plugins.reports),
        ] {
            Self::set(flag, on);
        }
        self.system_indices
            .set(&config.snapshots.system_index_patterns);
    }

    /// Whether `flag` is on now.
    #[must_use]
    pub fn on(flag: &AtomicBool) -> bool {
        flag.load(Ordering::Relaxed)
    }

    /// Sets `flag`, as a node's configuration does at start.
    pub fn set(flag: &AtomicBool, on: bool) {
        flag.store(on, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::PluginGates;
    use oss_types::settings::Source;

    struct Held(BTreeMap<&'static str, &'static str>);

    impl Source for Held {
        fn value(&self, key: &str) -> Option<&str> {
            self.0.get(key).copied()
        }
    }

    #[test]
    fn the_register_turns_a_plugin_off_and_on_and_an_unset_key_is_its_default() {
        let gates = PluginGates::default();
        PluginGates::set(&gates.reports, true);
        gates.apply(&Held([("serverless.reports.enabled", "false")].into()));
        assert!(!PluginGates::on(&gates.reports));
        assert!(PluginGates::on(&gates.sql), "unset: the default, true");
        gates.apply(&Held(BTreeMap::new()));
        assert!(PluginGates::on(&gates.reports));
    }

    #[test]
    fn the_register_turns_search_pipelines_on_and_an_unset_key_is_off() {
        let gates = PluginGates::default();
        gates.apply(&Held(
            [("serverless.search.pipelines.enabled", "true")].into(),
        ));
        assert!(PluginGates::on(&gates.search_pipelines));
        gates.apply(&Held(BTreeMap::new()));
        assert!(!PluginGates::on(&gates.search_pipelines), "default off");
    }

    #[cfg(feature = "writer")]
    #[test]
    fn the_register_sets_the_system_indices_and_an_unset_key_clears_them() {
        let gates = PluginGates::default();
        gates.apply(&Held(
            [("serverless.system_indices.patterns", ".kibana*")].into(),
        ));
        assert!(gates.system_indices.contains(".kibana_1"));
        gates.apply(&Held(BTreeMap::new()));
        assert!(!gates.system_indices.contains(".kibana_1"));
    }

    #[test]
    fn a_value_the_setting_refuses_leaves_the_flag() {
        let gates = PluginGates::default();
        gates.apply(&Held([("serverless.ml.enabled", "maybe")].into()));
        assert!(!PluginGates::on(&gates.ml));
        PluginGates::set(&gates.ml, true);
        gates.apply(&Held([("serverless.ml.enabled", "maybe")].into()));
        assert!(PluginGates::on(&gates.ml));
    }

    #[test]
    fn the_action_timeout_follows_the_register_and_a_refused_value_leaves_it() {
        use std::sync::atomic::Ordering;
        let gates = PluginGates::default();
        assert_eq!(gates.ism_action_timeout_ms.load(Ordering::Relaxed), 0);
        gates.apply(&Held(BTreeMap::new()));
        assert_eq!(gates.ism_action_timeout_ms.load(Ordering::Relaxed), 300_000);
        gates.apply(&Held(
            [("serverless.ism.action_timeout_millis", "90000")].into(),
        ));
        assert_eq!(gates.ism_action_timeout_ms.load(Ordering::Relaxed), 90_000);
        // below the setting's floor, and past the step's claim: both refused
        for bad in ["5", "600000"] {
            gates.apply(&Held(
                [("serverless.ism.action_timeout_millis", bad)].into(),
            ));
            assert_eq!(gates.ism_action_timeout_ms.load(Ordering::Relaxed), 90_000);
        }
    }
}
