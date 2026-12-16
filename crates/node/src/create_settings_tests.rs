//! Tests of `create_settings`, split out for the module size limit.

use super::*;

fn given(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
        .collect()
}

#[test]
fn the_three_are_kept_sorted_and_a_null_is_dropped() {
    let mut set = given(&[(ROUTING_SHARDS, "8"), (REFRESH_INTERVAL, "5s")]);
    set.push((PARTITION_SIZE.to_owned(), None));
    let kept = checked(&set, 4, false, false).expect("valid");
    assert_eq!(
        kept,
        vec![
            (ROUTING_SHARDS.to_owned(), "8".to_owned()),
            (REFRESH_INTERVAL.to_owned(), "5s".to_owned()),
        ]
    );
}

#[test]
fn a_split_size_is_a_whole_number_of_bytes_from_a_kibibyte() {
    for good in ["1024", "32212254720"] {
        assert!(
            checked(&given(&[(SPLIT_MAX_UNIT_BYTES, good)]), 1, false, false).is_ok(),
            "{good}"
        );
    }
    for bad in ["1023", "-1", "30gb", ""] {
        assert!(
            checked(&given(&[(SPLIT_MAX_UNIT_BYTES, bad)]), 1, false, false).is_err(),
            "{bad}"
        );
    }
    #[cfg(feature = "writer")]
    {
        let setting = crate::writer::INDEX_SPLIT_MAX_UNIT_BYTES;
        assert_eq!(setting.key(), SPLIT_MAX_UNIT_BYTES);
        assert!(setting.parse("1023").is_err() && setting.parse("1024").is_ok());
    }
}

#[test]
fn a_refresh_interval_is_a_time_value_or_minus_one() {
    for good in ["1s", "500ms", "0", "-1"] {
        assert!(
            checked(&given(&[(REFRESH_INTERVAL, good)]), 1, false, false).is_ok(),
            "{good}"
        );
    }
    for bad in ["fast", "1", "-2", "1.5s", ""] {
        assert!(
            checked(&given(&[(REFRESH_INTERVAL, bad)]), 1, false, false).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn the_index_effort_is_a_dynamic_positive_signed_integer() {
    assert!(is_known(KNN_EF_SEARCH));
    assert!(!is_static(KNN_EF_SEARCH));
    for value in ["2", "02", "+2", "100", "2147483647"] {
        let kept = checked(&given(&[(KNN_EF_SEARCH, value)]), 1, false, false).unwrap();
        assert_eq!(kept[0].1, value);
    }
    for value in ["1", "-2", "2.5", " 1024 ", "2147483648"] {
        assert!(checked(&given(&[(KNN_EF_SEARCH, value)]), 1, false, false).is_err());
    }
}

#[test]
fn the_percolator_text_mode_is_true_or_false_and_static() {
    for v in ["true", "false"] {
        let got = checked(&given(&[(PERCOLATOR_UNMAPPED_AS_TEXT, v)]), 1, false, false);
        assert_eq!(got.expect("kept").len(), 1, "{v}");
    }
    assert!(
        checked(
            &given(&[(PERCOLATOR_UNMAPPED_AS_TEXT, "yes")]),
            1,
            false,
            false
        )
        .is_err()
    );
    assert!(is_known(PERCOLATOR_UNMAPPED_AS_TEXT) && is_static(PERCOLATOR_UNMAPPED_AS_TEXT));
    #[cfg(feature = "reader")]
    assert_eq!(
        PERCOLATOR_UNMAPPED_AS_TEXT,
        oss_reader::unmapped::MAP_UNMAPPED_AS_TEXT
    );
}

#[test]
fn the_partition_size_is_below_the_shard_count_or_one_for_one_shard() {
    let size =
        |n: &str, shards| checked(&given(&[(PARTITION_SIZE, n)]), shards, false, false).is_ok();
    assert!(size("1", 1) && !size("2", 1) && !size("0", 1));
    assert!(size("1", 4) && size("3", 4) && !size("4", 4) && !size("0", 4));
    assert!(!size("x", 4));
}

#[test]
fn the_routing_shards_are_a_multiple_of_the_shard_count() {
    let routing =
        |n: &str, shards| checked(&given(&[(ROUTING_SHARDS, n)]), shards, false, false).is_ok();
    assert!(routing("4", 4) && routing("8", 4) && routing("1024", 4));
    assert!(!routing("2", 4) && !routing("6", 4) && !routing("0", 4) && !routing("x", 4));
}

#[test]
fn other_keys_are_refused_together_sorted_and_own_keys_pass() {
    let set = given(&[
        ("index.blocks.write", "x"),
        ("index.b", "1"),
        ("own", "1"),
        (REFRESH_INTERVAL, "1s"),
    ]);
    let err = refuse_others(&set, |k| k == "own").expect_err("refused");
    assert_eq!(err.status(), 501);
    assert!(
        err.as_exception()
            .expect("a body")
            .reason()
            .contains("settings [index.b, index.blocks.write]"),
        "{err:?}"
    );
    assert!(refuse_others(&given(&[("own", "1")]), |k| k == "own").is_ok());
}

// docs/specs/ebs-opt-in AC-1, AC-2, AC-4
#[test]
fn the_storage_mode_is_hybrid_until_ebs_is_built_and_the_gate_takes_three_modes() {
    let kept = checked(&given(&[(STORAGE_MODE, "hybrid")]), 1, false, false).expect("hybrid");
    assert_eq!(kept, vec![(STORAGE_MODE.to_owned(), "hybrid".to_owned())]);
    let ebs = checked(&given(&[(STORAGE_MODE, "ebs")]), 1, false, false).expect_err("ebs");
    let x = ebs.as_exception().expect("exception");
    assert_eq!((ebs.status(), x.kind()), (501, "unsupported_index_option"));
    assert!(
        x.reason().contains("quorum write log and EBS-only repair"),
        "{}",
        x.reason()
    );
    let bad = checked(&given(&[(STORAGE_MODE, "tape")]), 1, false, false).expect_err("tape");
    assert_eq!(bad.status(), 400);
    assert!(is_static(STORAGE_MODE), "set at create only");
    for mode in ["off", "observe", "enforce"] {
        assert!(
            checked(&given(&[(COPIES_PUBLISH_GATE, mode)]), 1, false, false).is_ok(),
            "{mode}"
        );
    }
    let bad = checked(&given(&[(COPIES_PUBLISH_GATE, "on")]), 1, false, false).expect_err("on");
    assert_eq!(bad.status(), 400);
    assert!(!is_static(COPIES_PUBLISH_GATE), "dynamic");
    assert!(checked(&given(&[(COPIES_SPARE, "2")]), 1, false, false).is_ok());
    let bad = checked(&given(&[(COPIES_SPARE, "3")]), 1, false, false).expect_err("3");
    assert_eq!(bad.status(), 400);
    assert!(!is_static(COPIES_SPARE), "dynamic");
    assert!(
        refuse_others(&given(&[("index.remote_store.enabled", "false")]), |_| {
            false
        })
        .is_err()
    );
}
