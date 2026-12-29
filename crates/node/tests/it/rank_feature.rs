//! docs/specs/field-rank-feature AC-3 and AC-4, end to end: documents with
//! `rank_feature` values written through the writer and searched through
//! the reader. Expected scores come from Lucene's definitions of the
//! functions over the encoded value (`FeatureField`), written here.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic is on small numbers; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"pr":{"type":"rank_feature"},"neg":{"type":"rank_feature","positive_score_impact":false},"k":{"type":"keyword"}}}}"#;

/// Documents 1 to 20 hold `pr` and `neg` at their id; 21 and 22 hold neither.
const WITH: usize = 20;

/// The value `FeatureField` keeps of `v`: its frequency `bits >>> 15`, decoded.
fn kept(v: f32) -> f32 {
    f32::from_bits((v.to_bits() >> 15) << 15)
}

fn search(cluster: &Cluster, body: &str) -> Result<Vec<(usize, f64)>, String> {
    let r = cluster.call(0, "POST", "/feats/_search", Some(body));
    if r.status != 200 {
        return Err(r.text());
    }
    let v: serde_json::Value = serde_json::from_str(&r.text()).map_err(|e| e.to_string())?;
    let hits = v["hits"]["hits"].as_array().cloned().unwrap_or_default();
    let mut out: Vec<(usize, f64)> = hits
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().and_then(|s| s.parse().ok()).expect("id"),
                h["_score"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    Ok(out)
}

fn query(cluster: &Cluster, q: &str) -> Result<Vec<(usize, f64)>, String> {
    search(
        cluster,
        &format!(r#"{{"size":100,"_source":false,"query":{q}}}"#),
    )
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/feats", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for i in 1..=WITH + 2 {
        let doc = if i <= WITH {
            format!(r#"{{"pr":{i},"neg":"{i}","k":"x"}}"#)
        } else {
            r#"{"k":"y"}"#.to_owned()
        };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"feats\",\"_id\":\"{i}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the documents are searchable", 40, || {
        query(&cluster, r#"{"exists":{"field":"pr"}}"#).is_ok_and(|h| h.len() == WITH)
    });
    cluster
}

fn assert_scores(got: &[(usize, f64)], want: impl Fn(f32) -> f32, what: &str) {
    assert_eq!(got.len(), WITH, "{what}: {got:?}");
    for (id, score) in got {
        let w = f64::from(want(id_value(*id)));
        assert!(
            (score - w).abs() <= 1e-6 * w.abs().max(1.0),
            "{what}: doc {id} scored {score}, want {w}"
        );
    }
}

fn id_value(id: usize) -> f32 {
    // Small whole numbers: exact.
    #[allow(clippy::cast_precision_loss)]
    let v = id as f32;
    v
}

// docs/specs/field-rank-feature AC-3, AC-4
#[test]
fn each_function_scores_the_feature_and_refusals_carry_java_s_messages() {
    let cluster = cluster();
    let got = query(&cluster, r#"{"rank_feature":{"field":"pr","linear":{}}}"#).expect("linear");
    assert_scores(&got, kept, "linear");
    let got = query(
        &cluster,
        r#"{"rank_feature":{"field":"pr","saturation":{"pivot":8},"boost":2}}"#,
    )
    .expect("saturation");
    assert_scores(&got, |v| 2.0 * (1.0 - 8.0 / (kept(v) + 8.0)), "saturation");
    // Without a pivot, the feature's mean value: the mean frequency, decoded.
    let freqs: Vec<f64> = (1..=WITH)
        .map(|i| f64::from(kept(id_value(i)).to_bits() >> 15))
        .collect();
    let mean = (freqs.iter().sum::<f64>() / freqs.len() as f64) as f32;
    let pivot = f32::from_bits((mean as u32) << 15);
    let saturation = |v: f32| 1.0 - pivot / (kept(v) + pivot);
    for body in [
        r#"{"size":100,"_source":false,"query":{"rank_feature":{"field":"pr"}}}"#,
        // The `min_score` search scores without the searcher's rewrite.
        r#"{"size":100,"_source":false,"min_score":0,"query":{"rank_feature":{"field":"pr","saturation":{}}}}"#,
    ] {
        let got = search(&cluster, body).expect("default saturation");
        assert_scores(&got, saturation, body);
    }
    let got = query(
        &cluster,
        r#"{"rank_feature":{"field":"pr","log":{"scaling_factor":2}}}"#,
    )
    .expect("log");
    assert_scores(&got, |v| (2.0 + f64::from(kept(v))).ln() as f32, "log");
    let got = query(
        &cluster,
        r#"{"rank_feature":{"field":"pr","sigmoid":{"pivot":5,"exponent":0.6}}}"#,
    )
    .expect("sigmoid");
    let sigmoid = |v: f32| {
        let pa = 5f64.powf(f64::from(0.6f32));
        (1.0 - pa / (f64::from(kept(v)).powf(f64::from(0.6f32)) + pa)) as f32
    };
    assert_scores(&got, sigmoid, "sigmoid");
    // `positive_score_impact: false` indexed `1 / value`.
    let got = query(&cluster, r#"{"rank_feature":{"field":"neg","linear":{}}}"#).expect("neg");
    assert_scores(&got, |v| kept(1.0 / v), "neg");
    let e = query(
        &cluster,
        r#"{"rank_feature":{"field":"neg","log":{"scaling_factor":2}}}"#,
    )
    .expect_err("log on a negative impact");
    assert!(
        e.contains("Cannot use the [log] function with a field that has a negative score impact as it would trigger negative scores"),
        "{e}"
    );
    let e = query(&cluster, r#"{"rank_feature":{"field":"k"}}"#).expect_err("a keyword");
    assert!(
        e.contains("[rank_feature] query only works on [rank_feature] fields and features of [rank_features] fields, not [keyword]"),
        "{e}"
    );
    let e = query(
        &cluster,
        r#"{"rank_feature":{"field":"pr","saturation":{"pivot":-1}}}"#,
    )
    .expect_err("a negative pivot");
    assert!(e.contains("pivot must be > 0, got: -1.0"), "{e}");
    assert!(
        query(&cluster, r#"{"rank_feature":{"field":"nope"}}"#)
            .expect("unmapped")
            .is_empty()
    );
    // AC-4: `exists` is the feature's term; a term query is refused.
    let got = query(&cluster, r#"{"exists":{"field":"neg"}}"#).expect("exists");
    assert_eq!(
        got.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        (1..=WITH).collect::<Vec<_>>()
    );
    let e = query(&cluster, r#"{"term":{"pr":3}}"#).expect_err("term");
    assert!(
        e.contains("Queries on [rank_feature] fields are not supported"),
        "{e}"
    );
}
