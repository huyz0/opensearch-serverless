//! docs/specs/query-percolate AC-2, end to end: a stored query is checked by
//! the writer as `PercolatorFieldMapper.parse` checks it, so a bad one fails
//! the index request.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"},"n":{"type":"long"}}}}"#;

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    cluster
}

#[test]
fn a_stored_query_is_checked_when_it_is_indexed() {
    let cluster = cluster();
    let ok = cluster.call(
        0,
        "PUT",
        "/queries/_doc/1?refresh=true",
        Some(
            r#"{"query":{"bool":{"must":{"match":{"k":"x"}},"filter":{"range":{"n":{"gte":3}}}}}}"#,
        ),
    );
    assert_eq!(ok.status, 201, "{}", ok.text());
    let bad = cluster.call(0, "PUT", "/queries/_doc/2", Some(r#"{"query":{"bad":{}}}"#));
    assert_eq!(bad.status, 400, "{}", bad.text());
    let body: serde_json::Value = serde_json::from_str(&bad.text()).expect("json");
    assert_eq!(body["error"]["type"], "mapper_parsing_exception", "{body}");
    assert_eq!(body["error"]["reason"], "failed to parse", "{body}");
    assert_eq!(
        body["error"]["caused_by"]["type"], "parsing_exception",
        "{body}"
    );
    let two = cluster.call(
        0,
        "PUT",
        "/queries/_doc/3",
        Some(r#"{"query":[{"match_all":{}},{"match_all":{}}]}"#),
    );
    assert_eq!(two.status, 400, "{}", two.text());
    assert!(
        two.text()
            .contains("a document can only contain one percolator query"),
        "{}",
        two.text()
    );
    let got = cluster.call(0, "GET", "/queries/_doc/1", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert!(
        got.text().contains(r#""range":{"n":{"gte":3}}"#),
        "{}",
        got.text()
    );
    // Plain documents number their fields for the fast path; a document
    // with a query still takes the checked parse.
    for id in ["4", "5"] {
        let plain = cluster.call(
            0,
            "PUT",
            &format!("/queries/_doc/{id}"),
            Some(r#"{"k":"y","n":1}"#),
        );
        assert_eq!(plain.status, 201, "{}", plain.text());
    }
    let after = cluster.call(
        0,
        "PUT",
        "/queries/_doc/6",
        Some(r#"{"k":"z","n":2,"query":{"bad":{}}}"#),
    );
    assert_eq!(after.status, 400, "{}", after.text());
    let missing = cluster.call(0, "GET", "/queries/_doc/2", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
}
