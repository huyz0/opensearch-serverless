use super::tests::{env, held, held_none};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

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
    assert_eq!(none.write_pipeline_depth, 8);
    assert_eq!(none.write_limit.max_in_flight, 1024);
    assert!(none.merge.enabled, "merging defaults on");
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 3, "{warned:?}");
}
