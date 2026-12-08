//! The plugin knobs that moved to the cluster register: the register's value
//! beats the environment's, an unset key takes its default and the old
//! variable is named in a warning.

use super::tests::{env, held};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

fn held_none() -> impl oss_types::settings::Source {
    held(&[])
}

#[test]
fn the_plugin_bounds_come_from_the_register_and_their_variables_are_ignored_and_named() {
    let pairs = [("OSS_LTR_MAX_WINDOW", "5"), ("OSS_SQL_SIZE_LIMIT", "7")];
    let held = held(&[
        ("serverless.ltr.max_window", "500"),
        ("serverless.ltr.cache_ttl", "9"),
        ("serverless.ltr.cache_bytes", "2097152"),
        ("serverless.sql.size_limit", "50"),
        ("serverless.sql.max_buckets", "99"),
        ("serverless.sql.max_request_bytes", "4096"),
        ("serverless.geospatial.max_buckets_per_request", "8"),
        ("serverless.geospatial.index_fields", "false"),
        ("serverless.plugins.native.max_stuck", "2"),
        ("serverless.plugins.native.stuck_action", "exit"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.ltr_bounds.max_window, 500);
    assert_eq!(c.ltr_bounds.cache_ttl_secs, 9);
    assert_eq!(c.ltr_bounds.cache_bytes, 2_097_152);
    assert_eq!(c.sql_bounds.size_limit, 50);
    assert_eq!(c.sql_bounds.max_buckets, 99);
    assert_eq!(c.sql_bounds.max_request_bytes, 4_096);
    assert_eq!(c.geo.max_buckets, 8);
    assert!(!c.geo.fields);
    assert_eq!(c.plugins.native_stuck.max_stuck, 2);
    assert!(matches!(
        c.plugins.native_stuck.action,
        crate::plugins::StuckAction::Exit
    ));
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
fn the_plugin_host_and_ad_bounds_come_from_the_register_and_their_variables_are_ignored_and_named()
{
    let pairs = [("OSS_PLUGIN_TIMEOUT_MS", "5"), ("OSS_AD_MAX_SKEW_MS", "9")];
    let held = held(&[
        ("serverless.plugins.timeout_millis", "1500"),
        ("serverless.plugins.max_request_bytes", "4096"),
        ("serverless.alerting.backup_grace_millis", "250"),
        ("serverless.extensions.replay_fuel_factor", "4"),
        ("serverless.scripting.cache_ttl_seconds", "60"),
        ("serverless.ad.checkpoint_interval_ms", "2000"),
        ("serverless.ad.max_skew_ms", "100"),
        ("serverless.ad.visibility_lag_ms", "50"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.plugin_timeout_millis, 1_500);
    assert_eq!(c.plugin_max_request_bytes, 4_096);
    assert_eq!(c.plugins.alerting_backup_grace_millis, 250);
    assert_eq!(c.extensions_replay_factor, 4);
    assert_eq!(c.script_cache_ttl_secs, 60);
    assert_eq!(c.plugins.ad_bounds.checkpoint_interval_ms, 2_000);
    assert_eq!(c.plugins.ad_bounds.max_skew_ms, 100);
    assert_eq!(c.plugins.ad_bounds.visibility_lag_ms, 50);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.plugin_timeout_millis, 30_000, "the default, not 5");
    assert_eq!(
        none.plugins.ad_bounds.max_skew_ms, 5_000,
        "the default, not 9"
    );
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.plugins.timeout_millis"))
    );
}

#[test]
fn the_plugin_host_defaults_and_a_refused_value_fall_back_to_the_environments_defaults() {
    let held = held(&[("serverless.scripting.cache_ttl_seconds", "0")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &held)).expect("valid");
    assert_eq!(c.script_cache_ttl_secs, 10, "0 is out of range");
    assert_eq!(c.plugin_max_request_bytes, 10 << 20);
    assert_eq!(c.plugins.alerting_backup_grace_millis, 10_000);
    assert_eq!(c.extensions_replay_factor, 16);
}

#[test]
fn the_ml_geospatial_and_knn_memory_knobs_come_from_the_register_and_their_variables_are_ignored_and_named()
 {
    let pairs = [
        ("OSS_ML_AGENT_MAX_CALLS", "3"),
        ("OSS_KNN_TRAINING_MB", "1"),
    ];
    let held = held(&[
        ("serverless.ml.agent.max_steps", "4"),
        ("serverless.ml.agent.max_calls", "7"),
        ("serverless.ml.agent.max_tokens", "5000"),
        ("serverless.ml.models_percent", "5"),
        ("serverless.knn.training_mb", "64"),
        ("serverless.knn.models_mb", "32"),
        ("serverless.geospatial.max_download_bytes", "1048576"),
        ("serverless.geospatial.refresh_tick_seconds", "90"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &held)).expect("valid");
    assert_eq!(c.ml_agent.max_steps, 4);
    assert_eq!(c.ml_agent.max_calls, 7);
    assert_eq!(c.ml_agent.max_tokens, 5_000);
    assert_eq!(c.pool_sizes.ml_models_percent, 5);
    assert_eq!(c.pool_sizes.knn_training_bytes, 64 << 20);
    assert_eq!(c.pool_sizes.knn_models_bytes, 32 << 20);
    assert_eq!(c.geo.max_download_bytes, 1_048_576);
    assert_eq!(c.geo.tick_secs, 90);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held_none())).expect("valid");
    assert_eq!(none.ml_agent.max_calls, 20, "the default, not 3");
    assert_eq!(none.pool_sizes.knn_training_bytes, 256 << 20, "not 1 MB");
    assert_eq!(none.geo.max_download_bytes, 512 << 20);
    assert_eq!(none.geo.tick_secs, 3_600);
    let warned = warnings(&env(&pairs), &held);
    assert_eq!(warned.len(), 2, "{warned:?}");
}
