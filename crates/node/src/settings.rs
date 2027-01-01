//! Every setting this node's crates define, as one registry (the shell's
//! `ServerlessSettings`, which collects each module's provider).

use oss_types::settings::{Registry, RegistryError, Setting};

#[cfg(feature = "writer")]
pub(crate) mod clusters;
#[cfg(feature = "writer")]
pub(crate) mod clusters_fence;
#[cfg(feature = "writer")]
pub(crate) mod clusters_live;
#[cfg(feature = "writer")]
pub(crate) mod formed;
pub(crate) mod index_cache;
pub(crate) mod lifecycle;
pub(crate) mod membership;
pub(crate) mod plugin_bounds;
#[cfg(feature = "coordinator")]
pub(crate) mod replicas;
pub(crate) mod search_admission;
pub(crate) mod snapshots;
pub(crate) mod tenant;
pub(crate) mod warm;
#[cfg(all(feature = "writer", feature = "coordinator"))]
pub(crate) mod wildcard;
pub(crate) mod write_pipeline;

/// Whether this setting text can be emitted unchanged as a JSON integer.
#[cfg(feature = "writer")]
pub(crate) fn unsigned_json_integer(text: &str) -> bool {
    text == "0"
        || (!text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit()))
}

/// The settings providers of the crates this binary was built with. Every
/// role runs on an object store, so each brings the store settings.
fn providers() -> Vec<&'static [&'static Setting]> {
    // ALLOC: one entry a crate, once a node.
    vec![
        #[cfg(any(feature = "reader", feature = "writer", feature = "coordinator"))]
        oss_blob::settings::SETTINGS,
        #[cfg(all(feature = "reader", feature = "writer"))]
        crate::usage_metrics::tracing_setting::SETTINGS,
        #[cfg(feature = "reader")]
        crate::newest_ask::SETTINGS,
        #[cfg(feature = "reader")]
        crate::state_role::settings::SETTINGS,
        #[cfg(feature = "reader")]
        crate::search::open_prefetch::SETTINGS,
        #[cfg(feature = "reader")]
        crate::vector_warm_setting::SETTINGS,
        #[cfg(feature = "reader")]
        crate::reader_ramp_setting::SETTINGS,
        #[cfg(feature = "reader")]
        crate::painless_setting::SETTINGS,
        #[cfg(feature = "reader")]
        crate::tail_overlay::SETTINGS,
        #[cfg(all(feature = "reader", feature = "writer"))]
        crate::commit_push::SETTINGS,
        #[cfg(all(feature = "reader", feature = "writer"))]
        crate::warm_setting::SETTINGS,
        #[cfg(all(feature = "reader", feature = "coordinator"))]
        crate::search::prune::SETTINGS,
        #[cfg(all(feature = "reader", feature = "coordinator"))]
        crate::search::cold_cap::SETTINGS,
        #[cfg(feature = "reader")]
        crate::search::recheck::SETTINGS,
        #[cfg(feature = "reader")]
        crate::search::insights_setting::SETTINGS,
        #[cfg(feature = "reader")]
        crate::search::stop::SETTINGS,
        #[cfg(feature = "reader")]
        crate::search::insights_live::disconnect::SETTINGS,
        #[cfg(all(feature = "reader", feature = "coordinator"))]
        crate::search::fanout_cap::SETTINGS,
        #[cfg(all(feature = "writer", feature = "coordinator"))]
        crate::knn_setting::SETTINGS,
        #[cfg(all(feature = "writer", feature = "coordinator"))]
        crate::nested_setting::SETTINGS,
        #[cfg(all(feature = "writer", feature = "coordinator"))]
        wildcard::SETTINGS,
        #[cfg(feature = "coordinator")]
        replicas::SETTINGS,
        #[cfg(all(feature = "writer", feature = "coordinator"))]
        crate::by_query::reindex_settings::SETTINGS,
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        crate::plugin_proxy::divert::setting::SETTINGS,
        crate::geospatial_setting::SETTINGS,
        crate::page_cache_setting::SETTINGS,
        crate::security_setting::SETTINGS,
        crate::security_setting::knobs::SETTINGS,
        crate::security_setting::mirror::SETTINGS,
        crate::ad_setting::SETTINGS,
        crate::ism_setting::SETTINGS,
        crate::async_search_setting::SETTINGS,
        plugin_bounds::SETTINGS,
        crate::plugins_grpc_setting::SETTINGS,
        crate::plugins_native_setting::SETTINGS,
        crate::ml_setting::SETTINGS,
        crate::search_pipelines_setting::SETTINGS,
        crate::notifications_setting::SETTINGS,
        crate::jobs_setting::SETTINGS,
        crate::copies_setting::SETTINGS,
        crate::snapshot_ebs_setting::SETTINGS,
        crate::quorum_log_setting::SETTINGS,
        search_admission::SETTINGS,
        index_cache::SETTINGS,
        snapshots::SETTINGS,
        tenant::SETTINGS,
        #[cfg(feature = "writer")]
        clusters::SETTINGS,
        #[cfg(feature = "writer")]
        clusters_live::SETTINGS,
        #[cfg(feature = "writer")]
        clusters_fence::SETTINGS,
        membership::SETTINGS,
        warm::SETTINGS,
        write_pipeline::SETTINGS,
        lifecycle::SETTINGS,
        crate::ltr_setting::SETTINGS,
        crate::sql_setting::SETTINGS,
        crate::observability_setting::SETTINGS,
        crate::reports_setting::SETTINGS,
        #[cfg(feature = "extensions")]
        crate::extension_setting::SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::SPLIT_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::migrate::settings::SETTINGS,
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        crate::index_assemble::replication_route::settings::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::log::settings::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::takeover::fanout::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::admission::settings::SETTINGS,
        #[cfg(feature = "writer")]
        oss_cluster::early_revoke::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::publish::lazy::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::publish::staging::SETTINGS,
        #[cfg(feature = "writer")]
        oss_janitor::settings::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::bucket::settings::SETTINGS,
        #[cfg(feature = "writer")]
        oss_writer::bucket::policy::SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::hold::SETTINGS,
        #[cfg(feature = "writer")]
        crate::forward::lapse::SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::PROACTIVE_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::HIBERNATE_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::CAPACITY_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::HAND_BACK_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::MERGE_SETTINGS,
        #[cfg(feature = "writer")]
        crate::writer::PACK_SETTINGS,
    ]
}

/// The node's settings registry.
///
/// # Errors
///
/// [`RegistryError`] when two crates define one key, or a definition breaks
/// the registry's rules: a fault in the build, so the node refuses to start.
pub fn registry() -> Result<Registry, RegistryError> {
    Registry::new(&providers())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nodes_settings_form_a_valid_registry() {
        let registry = registry().expect("the node's settings pass the registry's rules");
        let keys: Vec<&str> = registry.all().map(|s| s.key).collect();
        if cfg!(any(
            feature = "reader",
            feature = "writer",
            feature = "coordinator"
        )) {
            assert!(keys.contains(&"serverless.store.type"), "{keys:?}");
            let writer = cfg!(feature = "writer");
            let reader = cfg!(feature = "reader");
            assert_eq!(
                keys.contains(&"serverless.extensions.pins.allowed"),
                cfg!(feature = "extensions")
            );
            assert_eq!(
                keys.contains(&"serverless.reader.newest_commit_ask"),
                reader
            );
            assert_eq!(
                keys.contains(&"serverless.search.tail_overlay.enabled"),
                reader
            );
            assert_eq!(
                keys.contains(&"serverless.reader.open_prefetch.enabled"),
                reader
            );
            assert_eq!(
                keys.contains(&"index.serverless.reader.open_prefetch.enabled"),
                reader
            );
            assert_eq!(
                keys.contains(&"serverless.scripting.painless.native_compile"),
                reader
            );
            assert_eq!(keys.contains(&"serverless.lease.early_revoke"), writer);
            assert_eq!(
                keys.contains(&"serverless.wal.node_log.publish_max_age_millis"),
                writer
            );
            assert_eq!(
                keys.contains(&"serverless.publish.max_unpublished_operations"),
                writer
            );
            assert_eq!(keys.contains(&"serverless.wal.node_log.idle_flush"), writer);
            assert_eq!(
                keys.contains(&"serverless.write.backpressure.max_in_flight"),
                writer
            );
            for key in [
                "serverless.takeover.proactive.enabled",
                "serverless.takeover.proactive.reapers",
                "serverless.takeover.proactive.max_concurrent",
                "serverless.takeover.proactive.pass_millis",
                "serverless.takeover.proactive.rust_reapers_only",
                "serverless.activation.hibernate_after_millis",
                "serverless.activation.give_back_after_millis",
                "serverless.activation.max_shards",
                "serverless.activation.evict_after_millis",
                "serverless.activation.evict_headroom_percent",
                "serverless.activation.pinned_indexes",
                "serverless.activation.hand_off.enabled",
                "serverless.placement.hand_back.enabled",
                "serverless.writer.merge.enabled",
                "serverless.writer.merge.segments_per_tier",
                "serverless.writer.merge.max_merge_at_once",
                "serverless.writer.merge.max_merged_segment_mb",
                "serverless.writer.merge.stock_off_lock",
                "serverless.wal.node_log.commits.staging",
                "serverless.wal.node_log.commits.checkpoint_millis",
                "serverless.wal.node_log.commits.pressure_flush",
                "serverless.wal.node_log.commits.logged",
                "serverless.wal.node_log.commits.open_from_logged",
            ] {
                assert_eq!(keys.contains(&key), writer, "{key}");
            }
        } else {
            assert!(keys.is_empty());
        }
    }

    /// Every setting a crate lists for the registry is collected by a node
    /// built with every role, so a new setting or provider needs no count
    /// edited here.
    #[test]
    #[cfg(all(
        feature = "reader",
        feature = "writer",
        feature = "coordinator",
        feature = "extensions"
    ))]
    // A test reads each source file whole: they are small, and only here.
    #[allow(clippy::disallowed_methods)]
    fn every_provided_setting_in_the_workspace_is_registered() {
        /// The keys each `*Setting::new(` in `text` defines.
        fn defined(text: &str) -> Vec<String> {
            let direct = text
                .split("Setting::new(")
                .skip(1)
                .filter_map(|rest| rest.trim_start().strip_prefix('"'));
            // A knob file defines its settings through `name!(CONST, "key", ..)`.
            let by_macro = ["text!(", "text_or!(", "flag!(", "number!("]
                .iter()
                .flat_map(|m| text.split(m).skip(1))
                .filter_map(|rest| rest.split_once(','))
                .filter_map(|(_, rest)| rest.trim_start().strip_prefix('"'));
            direct
                .chain(by_macro)
                .filter_map(|rest| rest.split_once('"').map(|(key, _)| key.to_owned()))
                .collect()
        }

        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("reads").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }

        let registry = registry().expect("registry");
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        sources(&crates, &mut files);
        let mut seen = std::collections::BTreeSet::new();
        for file in files {
            let text = std::fs::read_to_string(&file).expect("reads");
            let provides = text.lines().any(|l| {
                (l.starts_with("pub static ") || l.starts_with("pub(crate) static "))
                    && l.contains("SETTINGS: &[&Setting]")
            });
            if !provides {
                continue;
            }
            // A provider's own submodules (`<stem>/*.rs`) define keys too.
            let mut texts = vec![text];
            let mut subs = Vec::new();
            let dir = file.with_extension("");
            if dir.is_dir() {
                sources(&dir, &mut subs);
            }
            for sub in subs {
                texts.push(std::fs::read_to_string(&sub).expect("reads"));
            }
            for key in texts.iter().flat_map(|t| defined(t)) {
                assert!(
                    registry.get(&key).is_some(),
                    "{key}, defined in {}, is not in the node's registry: add its SETTINGS to providers()",
                    file.display()
                );
                seen.insert(key);
            }
        }
        let registered: std::collections::BTreeSet<String> =
            registry.all().map(|s| s.key.to_owned()).collect();
        assert_eq!(
            seen, registered,
            "every registered key is defined in a provider's file"
        );
    }
}
