//! docs/specs/sort-field-options AC-6: over three shards through REST, a
//! keyword sort's `missing: _first` puts documents without the field first in
//! both directions, and a multi-valued keyword sorts by its least value
//! ascending and its greatest descending.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":3}},"mappings":{"properties":{"tag":{"type":"keyword"},"n":{"type":"long"}}}}"#;

const DOCS: &[(&str, &str)] = &[
    ("1", r#"{"tag":"m","n":1}"#),
    ("2", r#"{"n":2}"#),
    ("3", r#"{"tag":["a","z"],"n":3}"#),
    ("4", r#"{"n":4}"#),
    ("5", r#"{"tag":"k","n":5}"#),
    ("6", r#"{"tag":"q","n":6}"#),
];

fn ids(cluster: &Cluster, body: &str) -> Vec<String> {
    let r = cluster.call(0, "POST", "/tags/_search", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn missing_first_and_the_default_mode_hold_across_shards() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/tags", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (id, doc) in DOCS {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"tags\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let sort = |order: &str, missing: &str| {
        format!(
            r#"{{"size":10,"sort":[{{"tag":{{"order":"{order}","missing":"{missing}"}}}},{{"n":"asc"}}]}}"#
        )
    };
    wait_for("every document is searchable", 40, || {
        ids(&cluster, &sort("asc", "_last")).len() == DOCS.len()
    });
    assert_eq!(
        ids(&cluster, &sort("asc", "_first")),
        ["2", "4", "3", "5", "1", "6"]
    );
    assert_eq!(
        ids(&cluster, &sort("desc", "_first")),
        ["2", "4", "3", "6", "1", "5"]
    );
    assert_eq!(
        ids(&cluster, &sort("asc", "_last")),
        ["3", "5", "1", "6", "2", "4"]
    );
    assert_eq!(
        ids(&cluster, &sort("desc", "_last")),
        ["3", "6", "1", "5", "2", "4"]
    );
}
