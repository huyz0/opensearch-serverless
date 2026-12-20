//! docs/specs/join-queries AC-3 and AC-4, end to end: `has_child` and
//! `has_parent` over parents and children written through the writer in two
//! refreshes, so the join maps two segments by global ordinal. The inner
//! queries are constant-scored, so each expected score is plain arithmetic.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic is on small numbers; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

mod suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"j":{"type":"join","relations":{"question":"answer"}},"k":{"type":"keyword"}}}}"#;

/// Two refreshes: q1 with answers a1 (`x`) and a2 (`y`), then q2 with a3
/// (`x`), q3 with a5 (`z`, which the inner query does not match), and a4
/// (`x`), a child of q1 in the later segment.
const BATCHES: [&[(&str, Option<&str>, &str)]; 2] = [
    &[
        ("q1", None, r#"{"j":"question","k":"p"}"#),
        (
            "a1",
            Some("q1"),
            r#"{"j":{"name":"answer","parent":"q1"},"k":"x"}"#,
        ),
        (
            "a2",
            Some("q1"),
            r#"{"j":{"name":"answer","parent":"q1"},"k":"y"}"#,
        ),
    ],
    &[
        ("q2", None, r#"{"j":"question"}"#),
        ("q3", None, r#"{"j":"question"}"#),
        (
            "a3",
            Some("q2"),
            r#"{"j":{"name":"answer","parent":"q2"},"k":"x"}"#,
        ),
        (
            "a5",
            Some("q3"),
            r#"{"j":{"name":"answer","parent":"q3"},"k":"z"}"#,
        ),
        (
            "a4",
            Some("q1"),
            r#"{"j":{"name":"answer","parent":"q1"},"k":"x"}"#,
        ),
    ],
];

/// Answers `x` score 2, answers `y` score 5.
const ANSWERS: &str = r#"{"bool":{"should":[{"constant_score":{"filter":{"term":{"k":"x"}},"boost":2}},{"constant_score":{"filter":{"term":{"k":"y"}},"boost":5}}]}}"#;

fn hits(cluster: &Cluster, query: &str) -> Result<Vec<(String, f64)>, String> {
    let body = format!(r#"{{"size":100,"_source":false,"query":{query}}}"#);
    let r = cluster.call(0, "POST", "/qa/_search", Some(&body));
    if r.status != 200 {
        return Err(r.text());
    }
    let v: serde_json::Value = serde_json::from_str(&r.text()).map_err(|e| e.to_string())?;
    let mut out: Vec<(String, f64)> = v["hits"]["hits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().expect("id").to_owned(),
                h["_score"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn scored(cluster: &Cluster, query: &str) -> Vec<(String, f64)> {
    hits(cluster, query).expect(query)
}

fn want(pairs: &[(&str, f64)]) -> Vec<(String, f64)> {
    pairs.iter().map(|(id, s)| ((*id).to_owned(), *s)).collect()
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/qa", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut written = 0;
    for batch in BATCHES {
        let mut body = String::new();
        for (id, routing, doc) in batch {
            let routing = routing.map_or(String::new(), |r| format!(",\"routing\":\"{r}\""));
            body.push_str(&format!(
                "{{\"index\":{{\"_index\":\"qa\",\"_id\":\"{id}\"{routing}}}}}\n{doc}\n"
            ));
        }
        let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
        written += batch.len();
        wait_for("the batch is searchable", 40, || {
            hits(&cluster, r#"{"match_all":{}}"#).is_ok_and(|h| h.len() == written)
        });
    }
    cluster
}

// docs/specs/join-queries AC-3, AC-4
#[test]
fn parents_and_children_are_found_by_each_other_s_matches() {
    let cluster = cluster();
    let child = |extra: &str| {
        scored(
            &cluster,
            &format!(r#"{{"has_child":{{"type":"answer","query":{ANSWERS}{extra}}}}}"#),
        )
    };
    assert_eq!(child(""), want(&[("q1", 1.0), ("q2", 1.0)]));
    assert_eq!(
        child(r#","score_mode":"max""#),
        want(&[("q1", 5.0), ("q2", 2.0)])
    );
    assert_eq!(
        child(r#","score_mode":"sum""#),
        want(&[("q1", 9.0), ("q2", 2.0)])
    );
    assert_eq!(
        child(r#","score_mode":"avg""#),
        want(&[("q1", 3.0), ("q2", 2.0)])
    );
    assert_eq!(
        child(r#","score_mode":"min","boost":3"#),
        want(&[("q1", 6.0), ("q2", 6.0)])
    );
    assert_eq!(child(r#","min_children":3"#), want(&[("q1", 1.0)]));
    assert_eq!(child(r#","min_children":2,"max_children":2"#), want(&[]));
    assert_eq!(
        child(r#","score_mode":"sum","min_children":3"#),
        want(&[("q1", 9.0)])
    );
    assert_eq!(
        child(r#","score_mode":"max","max_children":1"#),
        want(&[("q2", 2.0)])
    );
    assert_eq!(child(r#","max_children":1"#), want(&[("q2", 1.0)]));
    // A join is a clause like any other.
    assert_eq!(
        scored(
            &cluster,
            &format!(
                r#"{{"bool":{{"filter":[{{"has_child":{{"type":"answer","query":{ANSWERS}}}}}],"must_not":[{{"ids":{{"values":["q2"]}}}}]}}}}"#
            )
        ),
        want(&[("q1", 0.0)])
    );
    let parent = |extra: &str| {
        scored(
            &cluster,
            &format!(
                r#"{{"has_parent":{{"parent_type":"question","query":{{"constant_score":{{"filter":{{"term":{{"k":"p"}}}},"boost":3}}}}{extra}}}}}"#
            ),
        )
    };
    assert_eq!(parent(""), want(&[("a1", 1.0), ("a2", 1.0), ("a4", 1.0)]));
    assert_eq!(
        parent(r#","score":true"#),
        want(&[("a1", 3.0), ("a2", 3.0), ("a4", 3.0)])
    );
    assert_eq!(
        scored(
            &cluster,
            r#"{"has_parent":{"parent_type":"question","query":{"match_all":{}}}}"#
        ),
        want(&[
            ("a1", 1.0),
            ("a2", 1.0),
            ("a3", 1.0),
            ("a4", 1.0),
            ("a5", 1.0)
        ])
    );
    // A named join scores each hit again against the same segments.
    let body = format!(
        r#"{{"size":100,"_source":false,"query":{{"has_child":{{"type":"answer","query":{ANSWERS},"score_mode":"sum","_name":"n"}}}}}}"#
    );
    let r = cluster.call(0, "POST", "/qa/_search", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    let named = v["hits"]["hits"].as_array().expect("hits");
    assert_eq!(named.len(), 2, "{v}");
    for hit in named {
        assert_eq!(hit["matched_queries"], serde_json::json!(["n"]), "{hit}");
    }
    // A join the engine cannot resolve is the request's failure.
    let e = hits(
        &cluster,
        &format!(r#"{{"function_score":{{"query":{{"has_child":{{"type":"answer","query":{ANSWERS}}}}},"functions":[{{"weight":2}}]}}}}"#),
    )
    .expect_err("inside a function score");
    assert!(
        e.contains("illegal_argument_exception") && e.contains("cannot be resolved"),
        "{e}"
    );
    assert!(
        hits(
            &cluster,
            r#"{"has_child":{"type":"question","query":{"match_all":{}}}}"#
        )
        .expect_err("not a child")
        .contains("[has_child] join field [j] doesn't hold [question] as a child")
    );
}

#[test]
fn scoped_joins_use_the_shared_parent_id_across_refreshes() {
    let cluster = cluster();
    let child = |prefix: &str| {
        scored(
            &cluster,
            &format!(
                r#"{{"scoped_has_child":{{"type":"answer","query":{ANSWERS},"scope_prefix":"{prefix}","min_children":2,"score_mode":"sum"}}}}"#
            ),
        )
    };
    assert_eq!(child("q1"), want(&[("q1", 9.0)]));
    assert!(child("q2").is_empty());
    assert_eq!(
        scored(
            &cluster,
            r#"{"scoped_has_parent":{"parent_type":"question","query":{"match_all":{}},"scope_prefix":"q2"}}"#
        ),
        want(&[("a3", 1.0)])
    );
    assert_eq!(child("q1"), want(&[("q1", 9.0)]));
    assert!(child("missing").is_empty());
    assert_eq!(
        scored(
            &cluster,
            r#"{"scoped_has_child":{"type":"answer","scope_prefix":"q","query":{"match_all":{}}}}"#
        ),
        want(&[("q1", 1.0), ("q2", 1.0), ("q3", 1.0)])
    );
    assert_eq!(
        scored(
            &cluster,
            r#"{"scoped_has_parent":{"parent_type":"question","scope_prefix":"q2","score":true,"query":{"constant_score":{"filter":{"match_all":{}},"boost":3}}}}"#
        ),
        want(&[("a3", 3.0)])
    );
}

#[test]
#[ignore = "emulator timing, run in isolation with --ignored --nocapture"]
fn scoped_join_request_benchmark() {
    let cluster = cluster();
    let ordinary = r#"{"bool":{"must":[{"has_child":{"type":"answer","query":{"match_all":{}}}}],"filter":[{"ids":{"values":["q1"]}}]}}"#;
    let scoped =
        r#"{"scoped_has_child":{"type":"answer","scope_prefix":"q1","query":{"match_all":{}}}}"#;
    let want = want(&[("q1", 1.0)]);
    for (name, query) in [("filtered", ordinary), ("scoped", scoped)] {
        assert_eq!(scored(&cluster, query), want);
        let mut samples = Vec::new();
        for _ in 0..51 {
            let start = std::time::Instant::now();
            assert_eq!(scored(&cluster, query), want);
            samples.push(start.elapsed());
        }
        samples.sort();
        println!("{name} median {:?}", samples[25]);
    }
}
