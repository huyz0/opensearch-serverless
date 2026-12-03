//! `percentiles_bucket` and `extended_stats_bucket` parsed and computed
//! against the recorded Java (docs/specs/pipeline-aggs-bucket-stats).
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::compute::write_result;
use super::{BucketValue, PipelineAgg, PipelineKind, SiblingOptions};
use crate::dsl::parse_chunks;

const RECORDED: &str =
    include_str!("../../../../../fixtures/pipeline-aggs/java-bucket-stats-3.3.0.txt");

/// The recorder's `terms`: four buckets, the second's `avg` with no value.
const BUCKETS: &str = r#"{"buckets":[{"key":1,"doc_count":5,"a":{"value":10.0}},{"key":2,"doc_count":3,"a":{"value":null}},{"key":3,"doc_count":4,"a":{"value":4.0}},{"key":4,"doc_count":1,"a":{"value":-2.0}}]}"#;
const ONE: &str = r#"{"buckets":[{"key":1,"doc_count":5}]}"#;
const EMPTY: &str = r#"{"buckets":[]}"#;

fn line(name: &str) -> &'static str {
    RECORDED
        .lines()
        .find(|l| l.starts_with(&format!("{name} ")))
        .unwrap_or_else(|| panic!("no fixture {name}"))
}

fn recorded(name: &str) -> String {
    let json = line(name).splitn(3, ' ').nth(2).expect("json");
    json.strip_prefix(r#"{"p":{"#)
        .and_then(|j| j.strip_suffix("}}"))
        .expect("a body")
        .to_owned()
}

fn pipeline(kind: PipelineKind, count: bool, insert_zeros: bool) -> PipelineAgg {
    PipelineAgg {
        name: "p".to_owned(),
        kind,
        path: String::new(),
        agg: "t".to_owned(),
        value: if count {
            BucketValue::Count
        } else {
            BucketValue::Sub {
                name: "a".to_owned(),
                metric: "value".to_owned(),
            }
        },
        insert_zeros,
        host: None,
        lag: 1,
        sort: None,
        script: None,
        options: None,
    }
}

fn with(kind: PipelineKind, options: SiblingOptions) -> PipelineAgg {
    PipelineAgg {
        options: Some(Box::new(options)),
        ..pipeline(kind, true, false)
    }
}

fn computed(p: &PipelineAgg, input: &str) -> String {
    let mut out = Vec::new();
    write_result(&mut out, p, input.as_bytes()).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

const CHOSEN: [f64; 5] = [0.0, 33.3, 50.0, 99.9, 100.0];

// AC-1
#[test]
fn both_kinds_give_the_bytes_java_wrote_for_both_gap_policies_and_paths() {
    for (tag, kind, ty) in [
        (
            "percentiles",
            PipelineKind::Percentiles,
            "percentiles_bucket",
        ),
        (
            "extended",
            PipelineKind::ExtendedStats,
            "extended_stats_bucket",
        ),
    ] {
        assert_eq!(kind.result_type(), ty);
        assert_eq!(PipelineKind::from_name(ty), Some(kind));
        assert_eq!(kind.name(), ty);
        assert!(!kind.is_parent() && !kind.runs_script());
        for (path, count) in [("a", false), ("count", true)] {
            for (gap, zeros) in [("skip", false), ("insert_zeros", true)] {
                let name = format!("{tag}.{path}.{gap}");
                assert_eq!(
                    computed(&pipeline(kind, count, zeros), BUCKETS),
                    recorded(&name),
                    "{name}"
                );
                assert!(line(&name).contains(&format!(" {ty} ")), "{name}");
            }
        }
    }
}

// AC-2
#[test]
fn chosen_percents_keyed_or_not_and_no_values_give_the_recorded_bytes() {
    let percents = |p: &[f64], keyed| SiblingOptions::Percentiles {
        percents: p.to_vec(),
        keyed,
    };
    let kind = PipelineKind::Percentiles;
    assert_eq!(
        computed(&with(kind, percents(&CHOSEN, false)), BUCKETS),
        recorded("percentiles.unkeyed")
    );
    assert_eq!(
        computed(&with(kind, percents(&CHOSEN, true)), BUCKETS),
        recorded("percentiles.keyed")
    );
    assert_eq!(
        computed(&with(kind, percents(&[], true)), BUCKETS),
        recorded("percentiles.none")
    );
    assert_eq!(
        computed(&pipeline(kind, true, false), EMPTY),
        recorded("percentiles.empty")
    );
    let defaults = [1.0, 5.0, 25.0, 50.0, 75.0, 95.0, 99.0];
    assert_eq!(
        computed(&with(kind, percents(&defaults, false)), EMPTY),
        recorded("percentiles.empty_unkeyed")
    );
}

// AC-3
#[test]
fn sigma_no_buckets_and_one_bucket_give_the_recorded_bytes() {
    let kind = PipelineKind::ExtendedStats;
    assert_eq!(
        computed(&with(kind, SiblingOptions::Sigma(0.0)), BUCKETS),
        recorded("extended.sigma0")
    );
    assert_eq!(
        computed(&with(kind, SiblingOptions::Sigma(3.5)), BUCKETS),
        recorded("extended.sigma3_5")
    );
    assert_eq!(
        computed(&pipeline(kind, true, false), EMPTY),
        recorded("extended.empty")
    );
    assert_eq!(
        computed(&pipeline(kind, true, false), ONE),
        recorded("extended.one")
    );
}

fn parsed(ty: &str, inner: &str) -> Result<PipelineAgg, String> {
    let body = format!(
        r#"{{"aggs":{{"t":{{"terms":{{"field":"f"}}}},"p":{{"{ty}":{{"buckets_path":"t>_count"{inner}}}}}}}}}"#
    );
    parse_chunks([body.as_bytes()])
        .map(|s| s.pipelines[0].clone())
        .map_err(|e| e.into_failure().reason.clone())
}

fn message(name: &str) -> String {
    line(name)
        .split_once(" java.lang.IllegalArgumentException ")
        .expect("a refusal")
        .1
        .to_owned()
}

// AC-4
#[test]
fn options_are_read_defaulted_and_refused_as_java_does() {
    let p = parsed("percentiles_bucket", "").expect("parses");
    assert_eq!(p.kind, PipelineKind::Percentiles);
    assert_eq!(p.options, None);
    let p = parsed(
        "percentiles_bucket",
        r#","percents":[0,"33.3",50.0,99.9,100],"keyed":false"#,
    )
    .expect("parses");
    assert_eq!(
        p.options.as_deref(),
        Some(&SiblingOptions::Percentiles {
            percents: CHOSEN.to_vec(),
            keyed: false,
        })
    );
    let p = parsed("percentiles_bucket", r#","keyed":false"#).expect("parses");
    assert_eq!(
        p.options.as_deref(),
        Some(&SiblingOptions::Percentiles {
            percents: vec![1.0, 5.0, 25.0, 50.0, 75.0, 95.0, 99.0],
            keyed: false,
        })
    );
    for bad in ["101", "-1", "100.5"] {
        assert_eq!(
            parsed("percentiles_bucket", &format!(r#","percents":[50,{bad}]"#)),
            Err(message("fail.percents")),
            "{bad}"
        );
    }
    assert_eq!(message("fail.percents"), message("fail.percents_negative"));
    let p = parsed("extended_stats_bucket", "").expect("parses");
    assert_eq!((p.kind, p.options), (PipelineKind::ExtendedStats, None));
    let p = parsed("extended_stats_bucket", r#","sigma":3.5"#).expect("parses");
    assert_eq!(p.options.as_deref(), Some(&SiblingOptions::Sigma(3.5)));
    let p = parsed("extended_stats_bucket", r#","sigma":0"#).expect("parses");
    assert_eq!(p.options.as_deref(), Some(&SiblingOptions::Sigma(0.0)));
    assert_eq!(
        parsed("extended_stats_bucket", r#","sigma":-1"#),
        Err(message("fail.sigma"))
    );
    assert_eq!(
        parsed("extended_stats_bucket", r#","sigma":"2""#),
        Err("Unexpected token VALUE_STRING [sigma] in [p]".to_owned())
    );
    assert_eq!(
        parsed("extended_stats_bucket", r#","percents":[1]"#),
        Err("Unexpected token START_ARRAY [percents] in [p]".to_owned())
    );
    assert_eq!(
        parsed("percentiles_bucket", r#","sigma":1"#),
        Err("Unexpected token VALUE_NUMBER [sigma] in [p]".to_owned())
    );
    assert_eq!(
        parsed("percentiles_bucket", r#","keyed":"no""#),
        Err("Unexpected token VALUE_STRING [keyed] in [p]".to_owned())
    );
    assert_eq!(
        parsed("stats_bucket", r#","keyed":true"#),
        Err("Unexpected token VALUE_BOOLEAN [keyed] in [p]".to_owned())
    );
    assert_eq!(
        parsed("percentiles_bucket", r#","percents":[null]"#),
        Err(
            "Current token (VALUE_NULL) not numeric, can not use numeric value accessors"
                .to_owned()
        )
    );
}
