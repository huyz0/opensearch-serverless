//! The ip2geo datasource routes through a node: create, read, change, list
//! and delete, and what a refresh that cannot run says.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use serde_json::Value;
use suite_rig::{Cluster, wait_for};

const BASE: &str = "/_plugins/geospatial/ip2geo/datasource";

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    cluster
}

fn json(cluster: &Cluster, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let r = cluster.call(0, method, path, body);
    let v = serde_json::from_str(&r.text()).unwrap_or(Value::Null);
    (r.status, v)
}

fn one(v: &Value) -> &Value {
    &v["datasources"][0]
}

// docs/specs/geospatial AC-9
#[test]
fn a_datasource_is_created_read_changed_listed_and_deleted() {
    let cluster = cluster();
    let url = r#"{"endpoint":"https://not-allowed.example/m.json"}"#;
    let (status, v) = json(&cluster, "PUT", &format!("{BASE}/geo"), Some(url));
    assert_eq!(
        (status, &v["acknowledged"]),
        (200, &Value::Bool(true)),
        "{v}"
    );
    let (status, v) = json(&cluster, "PUT", &format!("{BASE}/geo"), Some(url));
    assert_eq!(status, 400, "{v}");
    assert_eq!(
        v["error"]["type"], "resource_already_exists_exception",
        "{v}"
    );

    let (status, v) = json(&cluster, "GET", &format!("{BASE}/geo"), None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(one(&v)["name"], "geo");
    assert_eq!(one(&v)["endpoint"], "https://not-allowed.example/m.json");
    assert_eq!(one(&v)["update_interval_in_days"], 3);
    // The refresh runs apart from the request and cannot reach this host.
    wait_for("the refresh fails", 30, || {
        let (_, v) = json(&cluster, "GET", &format!("{BASE}/geo"), None);
        one(&v)["state"] == "CREATE_FAILED"
    });
    let (_, v) = json(&cluster, "GET", &format!("{BASE}/geo"), None);
    assert!(
        one(&v)["error"]
            .as_str()
            .unwrap_or("")
            .contains("not allowed"),
        "{v}"
    );

    let (status, v) = json(
        &cluster,
        "PUT",
        &format!("{BASE}/geo/_settings"),
        Some(r#"{"update_interval_in_days":7}"#),
    );
    assert_eq!(status, 200, "{v}");
    let (_, v) = json(&cluster, "GET", &format!("{BASE}/geo"), None);
    assert_eq!(one(&v)["update_interval_in_days"], 7, "{v}");
    assert_eq!(one(&v)["endpoint"], "https://not-allowed.example/m.json");

    let (status, v) = json(&cluster, "GET", BASE, None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["datasources"].as_array().map(Vec::len), Some(1), "{v}");

    let (status, _) = json(&cluster, "DELETE", &format!("{BASE}/geo"), None);
    assert_eq!(status, 200);
    assert_eq!(
        json(&cluster, "DELETE", &format!("{BASE}/geo"), None).0,
        404
    );
    assert_eq!(json(&cluster, "GET", &format!("{BASE}/geo"), None).0, 404);
}

#[test]
fn a_definition_that_is_not_valid_or_a_missing_datasource_is_refused() {
    let cluster = cluster();
    let put = |name: &str, body: &str| json(&cluster, "PUT", &format!("{BASE}/{name}"), Some(body));
    for (name, body) in [
        ("geo", r#"{"endpoint":"ftp://e.org/m.json"}"#),
        ("geo", r#"{"update_interval_in_days":0}"#),
        ("geo", r#"{"nope":1}"#),
        ("geo", "not json"),
        ("Geo", "{}"),
    ] {
        let (status, v) = put(name, body);
        assert_eq!(status, 400, "{name} {body} {v}");
    }
    let (status, _) = json(
        &cluster,
        "PUT",
        &format!("{BASE}/missing/_settings"),
        Some("{}"),
    );
    assert_eq!(status, 404);
}

#[test]
fn an_eleventh_datasource_is_refused() {
    let cluster = cluster();
    let url = r#"{"endpoint":"https://not-allowed.example/m.json"}"#;
    for i in 0..10 {
        let (status, v) = json(&cluster, "PUT", &format!("{BASE}/d{i}"), Some(url));
        assert_eq!(status, 200, "{i} {v}");
    }
    let (status, v) = json(&cluster, "PUT", &format!("{BASE}/d10"), Some(url));
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("at most 10"),
        "{v}"
    );
}

// docs/specs/geospatial slice 8e
#[test]
fn the_stats_route_counts_datasources_by_state() {
    let cluster = cluster();
    let stats = "/_plugins/geospatial/ip2geo/_stats";
    let (status, v) = json(&cluster, "GET", stats, None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["datasources"]["count"], 0, "{v}");

    let url = r#"{"endpoint":"https://not-allowed.example/m.json"}"#;
    assert_eq!(
        json(&cluster, "PUT", &format!("{BASE}/geo"), Some(url)).0,
        200
    );
    wait_for("the refresh fails", 30, || {
        let (_, v) = json(&cluster, "GET", stats, None);
        v["datasources"]["create_failed"] == 1
    });
    let (_, v) = json(&cluster, "GET", stats, None);
    assert_eq!(v["datasources"]["count"], 1, "{v}");
    assert_eq!(v["datasources"]["available"], 0, "{v}");
    assert_eq!(v["datasources"]["creating"], 0, "{v}");
}
