//! docs/specs/index-merge-policy AC-1: stock's merge policy keys are checked
//! with stock's bounds and read into an index's policy.

use super::*;

fn reason(key: &str, value: &str) -> String {
    match check(key, value) {
        Err(e) => format!("{e:?}"),
        Ok(known) => panic!("{key}={value} accepted (known: {known})"),
    }
}

#[test]
fn each_key_takes_what_stock_takes() {
    for (key, value) in [
        (SEGMENTS_PER_TIER, "2"),
        (SEGMENTS_PER_TIER, "2.5"),
        (SEGMENTS_PER_TIER, "100"),
        (SEGMENTS_PER_TIER, " 4 "),
        (MAX_MERGE_AT_ONCE, "2"),
        (MAX_MERGE_AT_ONCE, "1000"),
        (MAX_MERGED_SEGMENT, "5gb"),
        (MAX_MERGED_SEGMENT, "0"),
        (FLOOR_SEGMENT, "2mb"),
        (DELETES_PCT_ALLOWED, "5"),
        (DELETES_PCT_ALLOWED, "50"),
        (EXPUNGE_DELETES_ALLOWED, "0"),
    ] {
        #[cfg(feature = "coordinator")]
        assert!(accepts(key), "{key}");
        assert_eq!(check(key, value).ok(), Some(true), "{key}={value}");
    }
    assert_eq!(check("index.codec", "zstd").ok(), Some(false));
    #[cfg(feature = "coordinator")]
    {
        assert!(!accepts("index.merge.policy."));
        assert!(!accepts("index.merge.scheduler.max_thread_count"));
    }
}

#[test]
fn a_value_stock_refuses_is_refused_with_stocks_message() {
    let tier = reason(SEGMENTS_PER_TIER, "1.5");
    assert!(
        tier.contains("Failed to parse value [1.5] for setting [index.merge.policy.segments_per_tier] must be >= 2.0"),
        "{tier}"
    );
    let at_once = reason(MAX_MERGE_AT_ONCE, "1");
    assert!(
        at_once.contains(
            "Failed to parse value [1] for setting [index.merge.policy.max_merge_at_once] must be >= 2"
        ),
        "{at_once}"
    );
    assert!(reason(MAX_MERGE_AT_ONCE, "2.5").contains("Failed to parse value [2.5]"));
    let size = reason(MAX_MERGED_SEGMENT, "5");
    assert!(size.contains("as a size in bytes"), "{size}");
    let pct = reason(DELETES_PCT_ALLOWED, "51");
    assert!(pct.contains("must be <= 50.0"), "{pct}");
    assert!(reason(DELETES_PCT_ALLOWED, "4.9").contains("must be >= 5.0"));
    assert!(reason(FLOOR_SEGMENT, "lots").contains("as a size in bytes"));
    assert!(reason(EXPUNGE_DELETES_ALLOWED, "-1").contains("must be >= 0.0"));
    assert!(reason(SEGMENTS_PER_TIER, "NaN").contains("must be >= 2.0"));
    assert!(reason(SEGMENTS_PER_TIER, "Infinity").contains("must be <= 1.7976931348623157E308"));
    // Java's parseDouble takes only `Infinity` and `NaN` spelled out.
    for spelled in ["inf", "infinity", "nan", "INF"] {
        assert!(
            reason(SEGMENTS_PER_TIER, spelled).contains(&format!(
                "Failed to parse value [{spelled}] for setting [{SEGMENTS_PER_TIER}]"
            )),
            "{spelled}"
        );
    }
    assert_eq!(check(SEGMENTS_PER_TIER, "2.5e1").ok(), Some(true));
    // Lucene's tiered policy refuses these when stock builds it.
    assert!(reason(MAX_MERGED_SEGMENT, "-1").contains("maxMergedSegmentMB must be >=0"));
    assert!(reason(FLOOR_SEGMENT, "0").contains("floorSegmentMB must be > 0.0"));
    assert!(reason(FLOOR_SEGMENT, "-1").contains("floorSegmentMB must be > 0.0"));
}

fn given(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn the_three_read_keys_make_the_policy_and_the_rest_change_nothing() {
    assert_eq!(policy(given(&[])), IndexMergePolicy::default());
    assert_eq!(
        policy(given(&[
            (SEGMENTS_PER_TIER, "16.9"),
            (MAX_MERGE_AT_ONCE, "12"),
            (MAX_MERGED_SEGMENT, "256mb"),
        ])),
        IndexMergePolicy {
            segments_per_tier: Some(16),
            max_merge_at_once: Some(12),
            max_merged_segment_bytes: Some(256 << 20),
        }
    );
    assert_eq!(
        policy(given(&[(MAX_MERGED_SEGMENT, "-1")])).max_merged_segment_bytes,
        None,
        "refused, so unset"
    );
    assert_eq!(
        policy(given(&[
            (FLOOR_SEGMENT, "2mb"),
            (DELETES_PCT_ALLOWED, "33"),
            (EXPUNGE_DELETES_ALLOWED, "5"),
        ])),
        IndexMergePolicy::default()
    );
    assert_eq!(
        policy(given(&[(SEGMENTS_PER_TIER, "1"), (MAX_MERGE_AT_ONCE, "x")])),
        IndexMergePolicy::default(),
        "a value that does not check is unset"
    );
}
