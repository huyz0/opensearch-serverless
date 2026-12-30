//! docs/specs/serverless-clusters, continuations: a point in time or a
//! scroll taken in one serverless cluster carries that cluster's id, and a
//! continuation sent to another cluster's node is sent on to it.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};
use crate::support;

/// The store requests a node has made, of every kind, from its metrics.
fn store_requests(node: &oss_node::boot::Node) -> f64 {
    let reply = support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply
        .text()
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{"))
        .filter_map(|l| l.rsplit(' ').next()?.trim().parse::<f64>().ok())
        .sum()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

// AC-16
#[test]
fn a_continuation_is_served_by_the_cluster_that_holds_its_view() {
    let (dir_a, dir_b) = (TempDir::new("continue-a"), TempDir::new("continue-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // globex -> 12846 (b), tenant-42 -> 3554 (a).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    let docs = "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1}\n{\"index\":{\"_id\":\"2\"}}\n{\"n\":2}\n{\"index\":{\"_id\":\"3\"}}\n{\"n\":3}\n";
    let (status, text) = send(&b, "POST", "/globex_x/_bulk?refresh=true", Some(docs));
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&b, "GET", "/globex_x/_count", None);
    assert!(text.contains(r#""count":3"#), "{status} {text}");

    // A point in time taken through a is taken in b, and its id says so.
    let (status, text) = send(
        &a,
        "POST",
        "/globex_x/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let pit = json(&text)["pit_id"].as_str().expect("id").to_owned();
    let (own, tag) = oss_format::split_view_tag(&pit);
    assert_eq!(tag, Some("b"), "{pit}");
    assert!(oss_format::looks_like_an_id(own), "{pit}");

    // A search of it through a is answered by b, the id echoed as given.
    let body = format!(r#"{{"pit":{{"id":"{pit}"}},"size":10}}"#);
    let (status, text) = send(&a, "POST", "/_search", Some(&body));
    assert_eq!(status, 200, "{text}");
    let answer = json(&text);
    assert_eq!(answer["pit_id"], pit.as_str(), "{text}");
    assert_eq!(answer["hits"]["hits"].as_array().map(Vec::len), Some(3));
    // And through b itself.
    let (status, text) = send(&b, "POST", "/_search", Some(&body));
    assert_eq!(status, 200, "{text}");
    // A terms lookup is read by the owner, never by the sender.
    let lookup = format!(
        r#"{{"pit":{{"id":"{pit}"}},"query":{{"terms":{{"n":{{"index":"globex_x","id":"2","path":"n"}}}}}}}}"#
    );
    let (status, text) = send(&a, "POST", "/_search", Some(&lookup));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        json(&text)["hits"]["hits"].as_array().map(Vec::len),
        Some(1)
    );

    // A tag naming no cluster finds no view; nor does one a cluster was
    // sent by another (a hop is never sent on).
    let stray = format!(r#"{{"pit":{{"id":"{own}.z"}}}}"#);
    let (status, text) = send(&a, "POST", "/_search", Some(&stray));
    assert_eq!(status, 404, "{text}");
    let r = support::request_with(
        a.addr(),
        "POST",
        "/_search",
        Some(body.as_bytes()),
        None,
        &[("x-serverless-hop", "b;1;16384/_")],
    );
    assert_eq!(r.status, 404, "{}", r.text());

    // The listing on b shows the tagged id.
    let (status, text) = send(&b, "GET", "/_search/point_in_time/_all", None);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(&pit), "{text}");

    // A scroll taken through a pages through a, from b's view.
    let (status, text) = send(
        &a,
        "POST",
        "/globex_x/_search?scroll=1m&size=2",
        Some(r#"{"sort":["_doc"]}"#),
    );
    assert_eq!(status, 200, "{text}");
    let first = json(&text);
    assert_eq!(first["hits"]["hits"].as_array().map(Vec::len), Some(2));
    let scroll = first["_scroll_id"].as_str().expect("scroll id").to_owned();
    let next = format!(r#"{{"scroll":"1m","scroll_id":"{scroll}"}}"#);
    let (status, text) = send(&a, "POST", "/_search/scroll", Some(&next));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        json(&text)["hits"]["hits"].as_array().map(Vec::len),
        Some(1),
        "{text}"
    );
    // Sending a continuation on makes no store request on the sender. Each
    // window is retried: a node's own polls may land in one, never in all.
    let quiet = (0..3).any(|_| {
        let before = store_requests(&a);
        for (path, body) in [
            ("/_search", body.as_str()),
            ("/_search", lookup.as_str()),
            ("/_search", stray.as_str()),
            ("/_search/scroll", next.as_str()),
        ] {
            let (status, _) = send(&a, "POST", path, Some(body));
            assert!(status == 200 || status == 404, "{status}");
        }
        store_requests(&a) - before == 0.0
    });
    assert!(quiet, "the sender read the store");
    // The meter counts: the owner read its store for the same searches.
    assert!(store_requests(&b) > 0.0);

    // A body kept to send on is at most the recording's bound: one at it is
    // sent, one past it refused before anything is sent.
    let max = oss_reader::dsl::MAX_RECORDED_BYTES;
    let padded = |len: usize| format!("{body}{}", " ".repeat(len - body.len()));
    let (status, text) = send(&a, "POST", "/_search", Some(&padded(max)));
    assert_eq!(status, 200, "{text}");
    let (status, _) = send(&a, "POST", "/_search", Some(&padded(max + 1)));
    assert_eq!(status, 413);
    // At the owner, whose view it is, the long body is served.
    let (status, text) = send(&b, "POST", "/_search", Some(&padded(max + 1)));
    assert_eq!(status, 200, "{text}");

    // Cleared through a, in b.
    let clear = format!(r#"{{"scroll_id":"{scroll}"}}"#);
    let (status, text) = send(&a, "DELETE", "/_search/scroll", Some(&clear));
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""num_freed":1"#), "{text}");

    // A second view released through a by its path, a stray body dropped.
    let (status, text) = send(
        &a,
        "POST",
        "/globex_x/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let second = json(&text)["pit_id"].as_str().expect("id").to_owned();
    let (status, text) = send(
        &a,
        "DELETE",
        &format!("/_search/point_in_time/{second}"),
        Some("{}"),
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""successful":true"#), "{text}");
    let gone = format!(r#"{{"pit":{{"id":"{second}"}}}}"#);
    let (status, text) = send(&b, "POST", "/_search", Some(&gone));
    assert_eq!(status, 404, "{text}");

    // Released through a by a body, and then not found by its path.
    let (status, text) = send(
        &a,
        "DELETE",
        "/_search/point_in_time",
        Some(&format!(r#"{{"pit_id":["{pit}"]}}"#)),
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""successful":true"#), "{text}");
    let (status, text) = send(&a, "DELETE", &format!("/_search/point_in_time/{pit}"), None);
    assert_eq!(status, 404, "{text}");
    let (status, text) = send(&b, "POST", "/_search", Some(&body));
    assert_eq!(status, 404, "{text}");

    // A view a takes for its own index carries a's id and is served there.
    let (status, text) = send(
        &a,
        "PUT",
        "/tenant-42_x/_doc/1?refresh=true",
        Some(r#"{"n":1}"#),
    );
    assert!(status == 200 || status == 201, "{status} {text}");
    let (status, text) = send(
        &b,
        "POST",
        "/tenant-42_x/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let ours = json(&text)["pit_id"].as_str().expect("id").to_owned();
    assert!(ours.ends_with(".a"), "{ours}");
    let (status, text) = send(
        &b,
        "DELETE",
        "/_search/point_in_time",
        Some(&format!(r#"{{"pit_id":"{ours}"}}"#)),
    );
    assert_eq!(status, 200, "{text}");
}

// AC-16
#[test]
fn without_a_map_ids_carry_no_tag() {
    let dir = TempDir::new("continue-none");
    let node = boot(dir.path(), "n1");
    let (status, text) = send(
        &node,
        "PUT",
        "/globex_x/_doc/1?refresh=true",
        Some(r#"{"n":1}"#),
    );
    assert!(status == 200 || status == 201, "{status} {text}");
    let (status, text) = send(
        &node,
        "POST",
        "/globex_x/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let pit = json(&text)["pit_id"].as_str().expect("id").to_owned();
    assert!(oss_format::looks_like_an_id(&pit), "{pit}");
    // A tagged id is read as its own part here: no map, nowhere to send it.
    let (status, text) = send(
        &node,
        "POST",
        "/_search",
        Some(&format!(r#"{{"pit":{{"id":"{pit}.b"}}}}"#)),
    );
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["pit_id"], format!("{pit}.b").as_str());

    // A view of several shards echoes a tag the client chose, escaped.
    let (status, text) = send(
        &node,
        "PUT",
        "/wide",
        Some(r#"{"settings":{"number_of_shards":2}}"#),
    );
    assert_eq!(status, 200, "{text}");
    for n in 1..=4 {
        let (status, text) = send(
            &node,
            "PUT",
            &format!("/wide/_doc/{n}?refresh=true"),
            Some(r#"{"n":1}"#),
        );
        assert!(status == 200 || status == 201, "{status} {text}");
    }
    let (status, text) = send(
        &node,
        "POST",
        "/wide/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let wide = json(&text)["pit_id"].as_str().expect("id").to_owned();
    let (status, text) = send(
        &node,
        "POST",
        "/_search",
        Some(&format!(r#"{{"pit":{{"id":"{wide}.x\"y"}}}}"#)),
    );
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["pit_id"], format!("{wide}.x\"y").as_str());
}

// AC-16
#[test]
fn a_secured_search_of_a_view_is_placed_before_its_view_is_read() {
    use crate::boot_security_dls::{admin, node_with};
    let dir = TempDir::new("continue-secured");
    let n = node_with(&dir, r#"{"index_permissions":[]}"#);
    // docs -> 7538 (a); b's origin takes no connection.
    let body = r#"{"persistent":{"serverless.clusters.origins":"a=http://127.0.0.1:1,b=http://127.0.0.1:1","serverless.clusters.self":"a","serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b"}}"#;
    let (status, text) = admin(&n, "PUT", "/_cluster/settings", Some(body));
    assert_eq!(status, 200, "{text}");
    let (status, text) = admin(
        &n,
        "POST",
        "/docs/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let pit = json(&text)["pit_id"].as_str().expect("id").to_owned();
    assert!(pit.ends_with(".a"), "{pit}");
    let search = |id: &str| {
        admin(
            &n,
            "POST",
            "/_search",
            Some(&format!(r#"{{"pit":{{"id":"{id}"}}}}"#)),
        )
    };
    let (status, text) = search(&pit);
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["pit_id"], pit.as_str());
    let (own, _) = oss_format::split_view_tag(&pit);
    // Another cluster's view is sent there (here: nothing answers) without
    // being looked for here, and an unknown cluster's is missing.
    let (status, text) = search("AAAAAAAAAAAAAAAAAAAAAA.b");
    assert_eq!(status, 503, "{text}");
    let (status, text) = search(&format!("{own}.z"));
    assert_eq!(status, 404, "{text}");
}

// AC-16
#[test]
fn a_view_search_percolating_an_indexed_document_is_placed_and_served() {
    let (dir_a, dir_b) = (TempDir::new("percolate-a"), TempDir::new("percolate-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    let mapping =
        r#"{"mappings":{"properties":{"query":{"type":"percolator"},"msg":{"type":"text"}}}}"#;
    let (status, text) = send(&b, "PUT", "/globex_q", Some(mapping));
    assert_eq!(status, 200, "{text}");
    for (id, doc) in [
        ("q1", r#"{"query":{"match":{"msg":"hello"}}}"#),
        ("d1", r#"{"msg":"hello there"}"#),
        ("d1", r#"{"msg":"hello again"}"#),
    ] {
        let (status, text) = send(
            &b,
            "PUT",
            &format!("/globex_q/_doc/{id}?refresh=true"),
            Some(doc),
        );
        assert!(status == 200 || status == 201, "{status} {text}");
    }
    let (status, text) = send(
        &a,
        "POST",
        "/globex_q/_search/point_in_time?keep_alive=1m",
        None,
    );
    assert_eq!(status, 200, "{text}");
    let pit = json(&text)["pit_id"].as_str().expect("id").to_owned();
    assert!(pit.ends_with(".b"), "{pit}");
    let found = |node: &oss_node::boot::Node, version: &str| {
        let body = format!(
            r#"{{"pit":{{"id":"{pit}"}},"query":{{"percolate":{{"field":"query","index":"globex_q","id":"d1"{version}}}}}}}"#
        );
        let (status, text) = send(node, "POST", "/_search", Some(&body));
        assert_eq!(status, 200, "{text}");
        assert!(text.contains(r#""_id":"q1""#), "{text}");
    };
    // Through the sender the indexed document is placed with a stand-in and
    // read by the owner; at the owner, too.
    found(&a, "");
    found(&b, "");
    // A version the stand-in does not have: the owner's own parse answers.
    found(&b, r#","version":2"#);
}
