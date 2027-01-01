//! docs/specs/ebs-merge-copies AC-3: the node's merge settings are read
//! from the register at start, and the old variables are warned and ignored.

use super::{env, held};
use crate::boot::config::NodeConfig;
use crate::boot::persisted::{over, warnings};
use crate::writer::MergeConfig;

const VARS: [(&str, &str); 4] = [
    ("OSS_WRITER_MERGE", "false"),
    ("OSS_WRITER_MERGE_SEGMENTS_PER_TIER", "4"),
    ("OSS_WRITER_MERGE_AT_ONCE", "6"),
    ("OSS_WRITER_MERGE_MAX_SEGMENT_MB", "16"),
];

#[test]
fn the_merge_settings_come_from_the_register_not_the_environment() {
    let none = held(&[]);
    let c = NodeConfig::from_lookup(over(env(&VARS), &none)).expect("valid");
    assert_eq!(
        c.merge,
        MergeConfig {
            enabled: true,
            segments_per_tier: 8,
            max_merge_at_once: 10,
            max_merged_segment_bytes: 64 << 20,
            stock_off_lock: false,
        },
        "the defaults, not the environment's"
    );
    let set = held(&[
        ("serverless.writer.merge.enabled", "false"),
        ("serverless.writer.merge.segments_per_tier", "16"),
        ("serverless.writer.merge.max_merge_at_once", "12"),
        ("serverless.writer.merge.max_merged_segment_mb", "128"),
        ("serverless.writer.merge.stock_off_lock", "true"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&VARS), &set)).expect("valid");
    assert_eq!(
        c.merge,
        MergeConfig {
            enabled: false,
            segments_per_tier: 16,
            max_merge_at_once: 12,
            max_merged_segment_bytes: 128 << 20,
            stock_off_lock: true,
        }
    );
    let named = warnings(&env(&VARS), &none);
    for (var, _) in VARS {
        assert!(
            named
                .iter()
                .any(|w| w.starts_with(&format!("{var} is ignored"))),
            "{var}: {named:?}"
        );
    }
}

#[test]
fn a_merge_value_the_setting_refuses_takes_the_default_and_is_named() {
    let bad = held(&[("serverless.writer.merge.segments_per_tier", "1")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &bad)).expect("valid");
    assert_eq!(c.merge.segments_per_tier, 8);
    let named = warnings(&env(&[]), &bad);
    assert!(
        named
            .iter()
            .any(|w| w.contains("serverless.writer.merge.segments_per_tier")),
        "{named:?}"
    );
}
