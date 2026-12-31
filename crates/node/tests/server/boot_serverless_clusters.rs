//! docs/specs/serverless-clusters: the slot map and its companions are
//! cluster settings, checked alone and judged against what they replace.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

use crate::support;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn put(node: &Node, settings: &str) -> (u16, String) {
    let body = format!(r#"{{"persistent":{{{settings}}}}}"#);
    let r = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

// AC-1, AC-2, AC-3, AC-6
#[test]
fn a_map_is_written_and_a_change_that_breaks_its_rules_is_refused() {
    let dir = TempDir::new("serverless-clusters");
    let node = boot(dir.path());
    let origins =
        r#""serverless.clusters.origins":"a=http://10.0.0.1:9200,b=http://10.0.0.2:9200""#;

    let shown = settings(&node);
    assert_eq!(
        shown["defaults"]["serverless.clusters.slots"], "",
        "{shown}"
    );
    assert_eq!(shown["defaults"]["serverless.clusters.self"], "", "{shown}");
    assert_eq!(
        shown["defaults"]["serverless.clusters.origins"], "",
        "{shown}"
    );

    // Checked alone: a map that misses slots.
    let (status, text) = put(&node, r#""serverless.clusters.slots":"1;_;0-99=a""#);
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("serverless.clusters.slots"), "{text}");

    // Judged: a map with no self is refused.
    let map = r#""serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b""#;
    let (status, text) = put(&node, &format!("{origins},{map}"));
    assert_eq!(status, 400, "{text}");

    let (status, text) = put(
        &node,
        &format!(r#"{origins},{map},"serverless.clusters.self":"a""#),
    );
    assert_eq!(status, 200, "{text}");

    // The epoch did not rise.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"1;_;0-99=a>b;100-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("epoch"), "{text}");
    // Self is set once.
    let (status, text) = put(&node, r#""serverless.clusters.self":"b""#);
    assert_eq!(status, 400, "{text}");
    // A move that keeps the rules.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"2;_;0-99=a>b;100-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");

    let shown = settings(&node);
    assert_eq!(
        shown["persistent"]["serverless.clusters.slots"],
        "2;_;0-99=a>b;100-8000=a;8001-16383=b"
    );
    assert_eq!(shown["persistent"]["serverless.clusters.self"], "a");
}

/// The start of every refusal of a name another serverless cluster holds.
const HELD_ELSEWHERE: &str = "the request names indices that another serverless cluster holds";

fn settings(node: &Node) -> Value {
    let r = support::request(
        node.addr(),
        "GET",
        "/_cluster/settings?flat_settings=true&include_defaults=true",
        None,
    );
    serde_json::from_str(&r.text()).expect("json")
}

/// The answer to a bulk of one document for `index`, sent on the root path.
fn bulk(node: &Node, index: &str) -> String {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\"}}}}\n{{\"n\":1}}\n");
    let r = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    assert_eq!(r.status, 200, "{}", r.text());
    r.text()
}

fn create(node: &Node, method: &str, path: &str) -> (u16, String) {
    let r = support::request(node.addr(), method, path, Some(b"{}"));
    (r.status, r.text())
}

/// `path`'s answer once it is `want`: the settings route applies the map it
/// writes, so the first answer is the one wanted; a later poll is a margin.
fn answered(node: &Node, method: &str, path: &str, want: u16) -> (u16, String) {
    let start = std::time::Instant::now();
    loop {
        let (status, text) = create(node, method, path);
        if status == want || start.elapsed() > std::time::Duration::from_secs(30) {
            return (status, text);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

// AC-7, AC-8
#[test]
fn a_name_is_created_only_in_a_slot_this_cluster_may_create_in() {
    let dir = TempDir::new("serverless-clusters-create");
    let node = boot(dir.path());
    // tenant-42 -> 3554 (a), globex -> 12846 (b), initech -> 11329 (b, then a).
    let (status, text) = put(
        &node,
        r#""serverless.clusters.origins":"a=http://10.0.0.1:9200,b=http://10.0.0.2:9200","serverless.clusters.self":"a","serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");

    // A path naming b's name is sent to b; a bulk item naming it is not,
    // and is refused here, naming no cluster.
    let text = bulk(&node, "globex_y");
    assert!(text.contains(HELD_ELSEWHERE), "{text}");
    assert!(!text.contains("[b]"), "{text}");
    assert!(text.contains(r#""status":400"#), "{text}");
    let (status, text) = create(&node, "PUT", "/tenant-42_x");
    assert_eq!(status, 200, "{text}");

    // initech's slot moves to this cluster and tenant-42's away from it:
    // a moving slot is its owner's, and its owner creates nothing in it...
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"2;_;0-3000=a;3001-4000=a>b;4001-8000=a;8001-12000=b>a;12001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");
    let text = bulk(&node, "tenant-42_y");
    assert!(text.contains("moves"), "{text}");
    assert!(text.contains(r#""status":503"#), "{text}");
    let text = bulk(&node, "initech_x");
    assert!(text.contains(HELD_ELSEWHERE), "{text}");

    // A move that is not frozen never ends at its target.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"3;_;0-3000=a;3001-4000=b@1;4001-8000=a;8001-12000=b>a!;12001-16383=b""#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("before its move is frozen"), "{text}");
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"3;_;0-3000=a;3001-4000=a>b;4001-8000=a;8001-12000=b>a!;12001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");

    // A gained slot creates nothing within the pause.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let (status, text) = put(
        &node,
        &format!(r#""serverless.clusters.slots":"4;_;0-8000=a;8001-12000=a@{now};12001-16383=b""#),
    );
    assert_eq!(status, 200, "{text}");
    let (status, text) = answered(&node, "PUT", "/initech_x", 503);
    assert_eq!(status, 503, "{text}");
    assert!(text.contains("gained"), "{text}");
    // A gained time never moves.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"5;_;0-8000=a;8001-12000=a@1000;12001-16383=b""#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("keeps its gained time"), "{text}");
}

fn ask(node: &Node, method: &str, path: &str, body: &str) -> Value {
    let r = support::request(node.addr(), method, path, Some(body.as_bytes()));
    assert_eq!(r.status, 200, "{path}: {}", r.text());
    serde_json::from_str(&r.text()).expect("json")
}

// AC-14
#[test]
fn an_item_naming_another_clusters_name_is_refused_alone() {
    let dir = TempDir::new("serverless-clusters-items");
    let node = boot(dir.path());
    // Indices made before a map was set: globex's slot then goes to b, so
    // its index here is misplaced and takes no more reads or writes.
    for index in ["globex_x", "tenant-42_x"] {
        let (status, text) = create(&node, "PUT", &format!("/{index}/_doc/1?refresh=true"));
        assert!(status == 200 || status == 201, "{text}");
    }
    let (status, text) = put(
        &node,
        r#""serverless.clusters.origins":"a=http://10.0.0.1:9200,b=http://10.0.0.2:9200","serverless.clusters.self":"a","serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");

    let refused = |item: &Value| {
        let text = item.to_string();
        assert!(text.contains(HELD_ELSEWHERE), "{text}");
        assert!(text.contains("illegal_argument_exception"), "{text}");
        assert!(!text.contains("[b]"), "{text}");
    };

    let body = "{\"index\":{\"_index\":\"globex_x\",\"_id\":\"2\"}}\n{\"n\":2}\n\
                {\"create\":{\"_index\":\"globex_x\",\"_id\":\"3\"}}\n{\"n\":3}\n\
                {\"update\":{\"_index\":\"globex_x\",\"_id\":\"1\"}}\n{\"doc\":{\"n\":4}}\n\
                {\"delete\":{\"_index\":\"globex_x\",\"_id\":\"1\"}}\n\
                {\"index\":{\"_index\":\"tenant-42_x\",\"_id\":\"2\"}}\n{\"n\":2}\n";
    let answer = ask(&node, "POST", "/_bulk?refresh=true", body);
    let items = answer["items"].as_array().expect("items");
    for (item, action) in items.iter().zip(["index", "create", "update", "delete"]) {
        assert_eq!(item[action]["status"], 400, "{answer}");
        refused(item);
    }
    assert_eq!(items[4]["index"]["status"], 201, "{answer}");

    // A path naming this cluster's index places its items too.
    let body = "{\"index\":{\"_index\":\"globex_x\"}}\n{\"n\":5}\n{\"index\":{}}\n{\"n\":5}\n";
    let answer = ask(&node, "POST", "/tenant-42_x/_bulk", body);
    let items = answer["items"].as_array().expect("items");
    assert_eq!(items[0]["index"]["status"], 400, "{answer}");
    refused(&items[0]);
    assert_eq!(items[1]["index"]["status"], 201, "{answer}");

    let body = r#"{"docs":[{"_index":"globex_x","_id":"1"},{"_index":"tenant-42_x","_id":"1"}]}"#;
    let answer = ask(&node, "POST", "/_mget", body);
    refused(&answer["docs"][0]);
    assert_eq!(answer["docs"][1]["found"], true, "{answer}");

    let body = "{\"index\":\"globex_x\"}\n{}\n{\"index\":\"tenant-42_x\"}\n{}\n\
                {\"index\":\"tenant-42_x,globex_x\"}\n{}\n\
                {\"index\":\"tenant-42_x,\"}\n{}\n";
    let answer = ask(&node, "POST", "/_msearch", body);
    let responses = answer["responses"].as_array().expect("responses");
    refused(&responses[0]);
    assert_eq!(responses[0]["status"], 400, "{answer}");
    assert_eq!(responses[1]["hits"]["total"]["value"], 3, "{answer}");
    refused(&responses[2]);
    // An empty name in a list is no name: it is not placed (its slot is b's).
    assert_eq!(responses[3]["hits"]["total"]["value"], 3, "{answer}");

    // A reindex names both its indices in the body: this cluster's pass...
    let r = support::request(
        node.addr(),
        "POST",
        "/_reindex?refresh=true",
        Some(br#"{"source":{"index":"tenant-42_x"},"dest":{"index":"tenant-42_x2"}}"#),
    );
    assert_eq!(r.status, 404, "{}", r.text());
    assert!(!r.text().contains(HELD_ELSEWHERE), "{}", r.text());
    // ...another's are refused.
    for body in [
        r#"{"source":{"index":"globex_x"},"dest":{"index":"tenant-42_y"}}"#,
        r#"{"source":{"index":"tenant-42_x"},"dest":{"index":"globex_y"}}"#,
    ] {
        let r = support::request(node.addr(), "POST", "/_reindex", Some(body.as_bytes()));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        assert!(r.text().contains(HELD_ELSEWHERE), "{}", r.text());
    }

    // A GeoJSON upload names its index in the body.
    let r = support::request(
        node.addr(),
        "POST",
        "/_plugins/_geospatial/geojson/_upload",
        Some(br#"{"index":"globex_x","field":"loc","type":"geo_point","data":{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{}}]}}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains(HELD_ELSEWHERE), "{}", r.text());

    let body = r#"{"docs":[{"_index":"globex_x","_id":"1"},{"_index":"tenant-42_x","_id":"1"}]}"#;
    let answer = ask(&node, "POST", "/_mtermvectors", body);
    refused(&answer["docs"][0]);
    assert_eq!(answer["docs"][1]["found"], true, "{answer}");
}
