//! docs/specs/geospatial AC-10: a GeoJSON upload through a node.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const UPLOAD: &str = "/_plugins/_geospatial/geojson/_upload";

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    cluster
}

fn point(lon: f64, lat: f64, name: &str) -> String {
    format!(
        r#"{{"type":"Feature","geometry":{{"type":"Point","coordinates":[{lon},{lat}]}},"properties":{{"name":"{name}"}}}}"#
    )
}

fn body(index: &str, features: &[String]) -> String {
    format!(
        r#"{{"index":"{index}","field":"loc","type":"geo_point","data":{{"type":"FeatureCollection","features":[{}]}}}}"#,
        features.join(",")
    )
}

// docs/specs/geospatial AC-10
#[test]
fn an_upload_creates_the_index_writes_the_points_and_names_a_bad_feature_by_position() {
    let cluster = cluster();
    let features = [
        point(-71.5, 41.25, "a"),
        r#"{"type":"Feature","geometry":null}"#.to_owned(),
        point(10.0, 95.0, "bad-lat"),
        point(2.35, 48.85, "c"),
    ];
    let r = cluster.call(0, "POST", UPLOAD, Some(&body("places", &features)));
    assert_eq!(r.status, 200, "{}", r.text());
    let answer: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    assert_eq!(answer["created"], true, "{answer}");
    assert_eq!(answer["uploaded"], 2, "{answer}");
    assert_eq!(answer["errors"], true, "{answer}");
    let failed: Vec<u64> = answer["failures"]
        .as_array()
        .expect("list")
        .iter()
        .map(|f| f["index"].as_u64().expect("index"))
        .collect();
    assert_eq!(failed, vec![1, 2], "{answer}");
    let mapping = cluster.call(0, "GET", "/places/_mapping", None);
    assert!(mapping.text().contains("geo_point"), "{}", mapping.text());
    cluster.call(0, "POST", "/places/_refresh", None);
    let found = cluster.call(
        0,
        "POST",
        "/places/_search",
        Some(r#"{"query":{"geo_distance":{"distance":"10km","loc":{"lat":48.85,"lon":2.35}}}}"#),
    );
    assert!(found.text().contains(r#""value":1"#), "{}", found.text());
    let stats = cluster.call(0, "GET", "/_plugins/_geospatial/_stats", None);
    assert!(
        stats.text().contains(r#""features":2"#) && stats.text().contains(r#""failures":2"#),
        "{}",
        stats.text()
    );
}

// docs/specs/geospatial AC-10
#[test]
fn an_existing_index_is_kept_and_an_oversized_upload_is_refused() {
    let cluster = cluster();
    let made = cluster.call(
        0,
        "PUT",
        "/kept",
        Some(
            r#"{"mappings":{"properties":{"loc":{"type":"geo_point"},"name":{"type":"keyword"}}}}"#,
        ),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let r = cluster.call(
        0,
        "POST",
        UPLOAD,
        Some(&body("kept", &[point(1.0, 2.0, "a")])),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains(r#""created":false"#), "{}", r.text());
    let many: Vec<String> = (0..10_001).map(|_| point(1.0, 2.0, "x")).collect();
    let r = cluster.call(0, "POST", UPLOAD, Some(&body("kept", &many)));
    assert_eq!(r.status, 413, "{}", r.text());
    let r = cluster.call(0, "POST", UPLOAD, Some(r#"{"index":"kept"}"#));
    assert_eq!(r.status, 400, "{}", r.text());
}
