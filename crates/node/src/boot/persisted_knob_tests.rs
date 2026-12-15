//! The knobs that moved to the cluster register, one test a group: the
//! register's value beats the environment's, an unset key takes its default
//! and the old variable is named in a warning.

use super::tests::{env, held};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

fn held_none() -> impl oss_types::settings::Source {
    held(&[])
}

#[test]
fn the_system_index_patterns_come_from_the_register_and_their_variable_is_ignored_and_named() {
    let pairs = [("OSS_SYSTEM_INDEX_PATTERNS", ".env*")];
    let held = held(&[("serverless.system_indices.patterns", ".kibana*,.tasks")]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.snapshots.system_index_patterns, ".kibana*,.tasks");
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.snapshots.system_index_patterns, "");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("serverless.system_indices.patterns"));
}

#[test]
fn the_search_admission_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_SEARCH_SLOTS", "5"),
        ("OSS_SEARCH_SHARD_ACTION", "true"),
    ];
    let held = held(&[
        ("serverless.search.slots", "12"),
        ("serverless.search.slots.fair_share_pct", "40"),
        ("serverless.search.shard_action.enabled", "false"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.search_slots.slots, 12);
    assert_eq!(c.search_slots.fair_share_pct, 40);
    assert!(!c.search_shard_action);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(
        none.search_slots.slots, 0,
        "the default, not the environment's 5"
    );
    assert!(none.search_shard_action);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(warned.iter().any(|w| w.contains("serverless.search.slots")));
}

#[test]
fn the_plugin_bounds_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [("OSS_LTR_MAX_WINDOW", "5"), ("OSS_SQL_SIZE_LIMIT", "7")];
    let held = held(&[
        ("serverless.ltr.max_window", "500"),
        ("serverless.sql.size_limit", "50"),
        ("serverless.sql.max_buckets", "99"),
        ("serverless.geospatial.max_buckets_per_request", "8"),
        ("serverless.geospatial.index_fields", "false"),
        ("serverless.plugins.native.max_stuck", "2"),
        ("serverless.plugins.native.stuck_action", "exit"),
        ("serverless.ltr.cache_ttl", "9"),
        ("serverless.ltr.cache_bytes", "2097152"),
        ("serverless.sql.max_request_bytes", "4096"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.ltr_bounds.max_window, 500);
    assert_eq!(c.sql_bounds.size_limit, 50);
    assert_eq!(c.sql_bounds.max_buckets, 99);
    assert_eq!(c.geo.max_buckets, 8);
    assert!(!c.geo.fields);
    assert_eq!(c.plugins.native_stuck.max_stuck, 2);
    assert!(matches!(
        c.plugins.native_stuck.action,
        crate::plugins::StuckAction::Exit
    ));
    assert_eq!(c.ltr_bounds.cache_ttl_secs, 9);
    assert_eq!(c.ltr_bounds.cache_bytes, 2_097_152);
    assert_eq!(c.sql_bounds.max_request_bytes, 4_096);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.ltr_bounds.max_window, 1_000, "the default, not 5");
    assert_eq!(none.sql_bounds.size_limit, 200, "the default, not 7");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.ltr.max_window"))
    );
}

#[test]
fn the_warm_write_and_merge_knobs_come_from_the_register_and_their_variables_are_ignored_and_named()
{
    let pairs = [
        ("OSS_PAGE_CACHE_DIR", "/tmp/tier"),
        ("OSS_PAGE_CACHE_BYTES", "67108864"),
        ("OSS_WARM_WIDTH", "9"),
        ("OSS_WRITE_PIPELINE_DEPTH", "3"),
        ("OSS_WRITER_MERGE", "false"),
    ];
    let held = held(&[
        ("serverless.warm.on_join", "true"),
        ("serverless.warm.width", "3"),
        ("serverless.write.pipeline_depth", "5"),
        ("serverless.write.backpressure.max_in_flight", "64"),
        ("serverless.writer.merge.enabled", "true"),
        ("serverless.writer.merge.segments_per_tier", "4"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    let warm = c.page_cache.expect("tier").warm.expect("warm on");
    assert_eq!(warm.width, 3, "the register's 3, not the environment's 9");
    assert_eq!(c.write_pipeline_depth, 5);
    assert_eq!(c.write_limit.max_in_flight, 64);
    assert!(
        c.merge.enabled,
        "the register's true, not the environment's false"
    );
    assert_eq!(c.merge.segments_per_tier, 4);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert!(
        none.page_cache.expect("tier").warm.is_none(),
        "warm defaults off"
    );
    assert_eq!(none.write_pipeline_depth, 64);
    assert_eq!(none.write_limit.max_in_flight, 1024);
    assert!(none.merge.enabled, "merging defaults on");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 3, "{warned:?}");
}

#[test]
fn the_lifecycle_knobs_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [
        ("OSS_PROACTIVE_REAPERS", "9"),
        ("OSS_HAND_OFF", "true"),
        ("OSS_EVICT_AFTER_MS", "1"),
        ("OSS_TAIL_OVERLAY", "false"),
        ("OSS_LOG_WINDOW_MILLIS", "250"),
    ];
    let held = held(&[
        ("serverless.takeover.proactive.reapers", "3"),
        ("serverless.activation.hand_off.enabled", "false"),
        ("serverless.activation.evict_after_millis", "9000"),
        ("serverless.search.tail_overlay.enabled", "true"),
        ("serverless.wal.node_log.window_millis", "200"),
        ("serverless.activation.pinned_indexes", "a, b"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.proactive_reapers, 3);
    assert!(!c.hand_off);
    assert_eq!(c.evict_after_millis, 9000);
    assert!(c.tail_overlay);
    assert_eq!(c.log_window.millis, 200);
    assert_eq!(c.pinned_indexes.len(), 2);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.proactive_reapers, 2);
    assert!(!none.hand_off);
    assert_eq!(none.evict_after_millis, 60_000);
    assert!(none.tail_overlay, "on by default");
    assert_eq!(none.log_window.millis, 100);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 5, "{warned:?}");
}

#[test]
fn the_cluster_timing_and_job_knobs_come_from_the_register_and_their_variables_are_ignored_and_named()
 {
    let pairs = [
        ("OSS_CLUSTER_SETTINGS_POLL_MS", "777"),
        ("OSS_JOBS_WORKERS", "3"),
        ("OSS_TOMBSTONE_SWEEP_MS", "5"),
        ("OSS_REGISTRY_ACTIVE_SHARDS", "false"),
    ];
    let held = held(&[
        ("serverless.cluster.settings_poll_millis", "2000"),
        ("serverless.jobs.workers", "16"),
        ("serverless.jobs.queue", "10"),
        ("serverless.tombstones.sweep_millis", "0"),
        ("serverless.lifecycle.retire_timeout_millis", "1000"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.meta.poll_millis, 2000);
    assert_eq!(c.plugins.job_workers, 16);
    assert_eq!(c.plugins.job_queue, 10);
    assert_eq!(c.tombstone_sweep_millis, 0);
    assert_eq!(c.retire_timeout_millis, 1000);
    assert!(c.plugins.registry_active_shards);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.meta.poll_millis, 10_000);
    assert_eq!(none.plugins.job_workers, 8);
    assert_eq!(none.tombstone_sweep_millis, 3_600_000);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 4, "{warned:?}");
}

#[test]
fn the_lease_drain_hint_and_commit_push_knobs_come_from_the_register_and_their_variables_are_ignored()
 {
    let pairs = [
        ("OSS_LEASE_REFRESH_MS", "9"),
        ("OSS_DRAIN_SETTLE_MS", "9"),
        ("OSS_PLUGIN_HINT_GAP_MS", "9999"),
        ("OSS_COMMIT_PUSH", "true"),
    ];
    let held = held(&[
        ("serverless.lease.refresh_millis", "2000"),
        ("serverless.lease.drain_settle_millis", "5000"),
        ("serverless.plugins.hint_gap_millis", "30000"),
        ("serverless.search.commit_push.enabled", "false"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.lease_refresh_millis, Some(2000));
    assert_eq!(c.drain_settle_millis, 5000);
    assert_eq!(c.plugin_hint_gap_millis, 30_000);
    assert!(!c.commit_push);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.lease_refresh_millis, None, "0 is as often as renewed");
    assert_eq!(none.drain_settle_millis, 40_000, "two thirds of the lease");
    assert_eq!(none.plugin_hint_gap_millis, 10_000);
    assert!(
        !none.commit_push,
        "auto is off while the tail overlay is on"
    );
    let auto_off = held_overlay_off();
    let c = NodeConfig::from_lookup(over(env(&[]), &auto_off)).expect("valid");
    assert!(c.commit_push, "auto is on while the tail overlay is off");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 4, "{warned:?}");
}

fn held_overlay_off() -> impl oss_types::settings::Source {
    held(&[("serverless.search.tail_overlay.enabled", "false")])
}

#[test]
fn the_pack_bucket_janitor_and_usage_knobs_come_from_the_register_and_their_variables_are_ignored()
{
    let pairs = [
        ("OSS_NODE_PACK_PUBLISH_THREADS", "3"),
        ("OSS_JANITOR_EVERY_MS", "5"),
        ("OSS_STORE_USAGE", "false"),
        ("OSS_BUCKETS_ENABLED", "true"),
        ("OSS_PROACTIVE_PASS_MS", "7"),
    ];
    let held = held(&[
        ("serverless.segments.node_pack.publish_threads", "16"),
        ("serverless.segments.node_pack.collect", "false"),
        ("serverless.janitor.every_millis", "30000"),
        ("serverless.store_usage.enabled", "true"),
        ("serverless.store_usage.max_indices", "50"),
        ("serverless.buckets.enabled", "false"),
        ("serverless.takeover.proactive.pass_millis", "9000"),
        ("serverless.reader.vector_warm.at_open", "true"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.node_packs.expect("on").publish_threads, 16);
    assert!(!c.node_packs.expect("on").collect);
    assert_eq!(c.janitor_every_millis, 30_000);
    assert!(c.store_usage);
    assert_eq!(c.store_usage_max_indices, 50);
    assert!(!c.buckets_enabled);
    assert_eq!(c.proactive_pass_millis, 9000);
    assert!(c.vector_warm_at_open);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.node_packs.expect("on").publish_threads, 8);
    assert!(none.node_packs.expect("on").collect, "collect defaults on");
    assert_eq!(none.janitor_every_millis, 60_000);
    assert!(none.store_usage);
    assert!(!none.buckets_enabled);
    assert_eq!(none.proactive_pass_millis, 60_000);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 5, "{warned:?}");
}

#[test]
fn the_template_and_pipeline_switches_come_from_the_register_and_their_variables_are_ignored() {
    let pairs = [
        ("OSS_INDEX_TEMPLATES", "true"),
        ("OSS_INGEST_PIPELINES", "true"),
    ];
    let held = held(&[
        ("serverless.index_templates.enabled", "false"),
        ("serverless.ingest.pipelines.enabled", "false"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert!(!c.authoring.index_templates);
    assert!(!c.authoring.ingest_pipelines);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert!(none.authoring.index_templates && none.authoring.ingest_pipelines);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
}

#[test]
fn the_branch_gateway_knobs_come_from_the_register_and_the_peer_variable_is_ignored_and_named() {
    let pairs = [("OSS_BRANCH_CHECK_PEER", "from-env")];
    let held = held(&[
        ("serverless.branch.cancellation_peer", "seed"),
        ("serverless.branch.cancellation_poll_millis", "400"),
        ("serverless.branch.gateway_max_operations", "32"),
        ("serverless.branch.index_check_reuse_millis", "0"),
    ]);
    let mut c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    crate::boot::gateway::setting::read(&mut c, &held).expect("valid");
    assert_eq!(c.branch_check_peer.as_deref(), Some("seed"));
    assert_eq!(c.branch_poll_millis, 400);
    assert_eq!(c.branch_max_operations, 32);
    assert_eq!(c.branch_index_reuse_millis, 0);
    let mut none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    crate::boot::gateway::setting::read(&mut none, &held_none()).expect("valid");
    assert_eq!(none.branch_check_peer, None);
    assert_eq!(none.branch_poll_millis, 1000);
    assert_eq!(none.branch_max_operations, 256);
    assert_eq!(none.branch_index_reuse_millis, 1000);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("serverless.branch.cancellation_peer"));
    let bad = super::tests::held(&[("serverless.branch.cancellation_poll_millis", "5")]);
    assert!(crate::boot::gateway::setting::read(&mut none, &bad).is_err());
}
