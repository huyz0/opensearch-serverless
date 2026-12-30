//! docs/specs/serverless-clusters, continuation lists: a release or clear
//! naming points in time or scrolls of several serverless clusters is split
//! by cluster, and a listing of every point in time asks every cluster.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

/// The store requests a node has made, of every kind, from its metrics.
fn store_requests(node: &oss_node::boot::Node) -> f64 {
    let reply = crate::support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply
        .text()
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{"))
        .filter_map(|l| l.rsplit(' ').next()?.trim().parse::<f64>().ok())
        .sum()
}

/// A tenant whose slot is at or past `from`.
fn tenant_at(from: u16) -> String {
    (0..10_000)
        .map(|i| format!("t{i}"))
        .find(|t| oss_format::slot_of(t) >= from)
        .expect("a tenant")
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn take(node: &oss_node::boot::Node, index: &str) -> String {
    let path = format!("/{index}/_search/point_in_time?keep_alive=1m");
    let (status, text) = send(node, "POST", &path, None);
    assert_eq!(status, 200, "{text}");
    json(&text)["pit_id"].as_str().expect("id").to_owned()
}

/// The ids a listing names, sorted.
fn listed(node: &oss_node::boot::Node) -> Vec<String> {
    let (status, text) = send(node, "GET", "/_search/point_in_time/_all", None);
    assert_eq!(status, 200, "{text}");
    let mut ids: Vec<String> = json(&text)["pits"]
        .as_array()
        .expect("pits")
        .iter()
        .map(|p| p["pit_id"].as_str().expect("id").to_owned())
        .collect();
    ids.sort();
    ids
}

/// Each id of a release's answer and whether it was released.
fn released(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = json(text)["pits"]
        .as_array()
        .expect("pits")
        .iter()
        .map(|p| {
            let id = p["pit_id"].as_str().expect("id").to_owned();
            (id, p["successful"] == true)
        })
        .collect();
    out.sort();
    out
}

fn scroll(node: &oss_node::boot::Node, index: &str) -> String {
    let path = format!("/{index}/_search?scroll=1m&size=1");
    let (status, text) = send(node, "POST", &path, Some(r#"{"sort":["_doc"]}"#));
    assert_eq!(status, 200, "{text}");
    json(&text)["_scroll_id"]
        .as_str()
        .expect("scroll id")
        .to_owned()
}

// AC-17
#[test]
fn a_list_of_continuations_is_split_by_the_cluster_holding_each() {
    let dirs = ["lists-a", "lists-b", "lists-c"].map(TempDir::new);
    let (a, b) = (boot(dirs[0].path(), "na"), boot(dirs[1].path(), "nb"));
    let c = boot(dirs[2].path(), "nc");
    let origins = format!(
        "a=http://{},b=http://{},c=http://{}",
        a.addr(),
        b.addr(),
        c.addr()
    );
    // tenant-42 -> 3554 (a), globex -> 12846 (b); c holds a range no index
    // here names.
    let slots = "1;_;0-8000=a;8001-15999=b;16000-16383=c";
    for (node, this) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        map(node, this, &origins, slots);
    }
    let docs = "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1}\n{\"index\":{\"_id\":\"2\"}}\n{\"n\":2}\n";
    let of_c_index = format!("{}_x", tenant_at(16000));
    for index in ["tenant-42_x", "globex_x", of_c_index.as_str()] {
        let path = format!("/{index}/_bulk?refresh=true");
        let (status, text) = send(&a, "POST", &path, Some(docs));
        assert_eq!(status, 200, "{text}");
    }

    // A listing through any cluster names every cluster's views.
    let (pa, pb) = (take(&a, "tenant-42_x"), take(&a, "globex_x"));
    let pc = take(&a, &of_c_index);
    let (status, text) = send(&a, "DELETE", &format!("/_search/point_in_time/{pc}"), None);
    assert_eq!(status, 200, "{text}");
    assert!(pa.ends_with(".a") && pb.ends_with(".b"), "{pa} {pb}");
    let mut both = vec![pa.clone(), pb.clone()];
    both.sort();
    assert_eq!(listed(&a), both);
    assert_eq!(listed(&b), both);
    assert_eq!(listed(&c), both);

    // A release through c names ids of a, b and none: each is released by
    // its own cluster, the stray one is not found, and a repeat is one entry.
    let (own_b, _) = oss_format::split_view_tag(&pb);
    let stray = format!("{own_b}.z");
    let body = serde_json::json!({ "pit_id": [pa, pb, stray, pb] }).to_string();
    // The sender reads no store for ids it does not hold. Each window is
    // retried: a node's own polls may land in one, never in all.
    let before = store_requests(&c);
    let (status, text) = send(&c, "DELETE", "/_search/point_in_time", Some(&body));
    assert_eq!(status, 200, "{text}");
    let quiet = store_requests(&c) - before == 0.0
        || (0..2).any(|_| {
            let before = store_requests(&c);
            let (status, _) = send(&c, "DELETE", "/_search/point_in_time", Some(&body));
            assert_eq!(status, 404);
            store_requests(&c) - before == 0.0
        });
    assert!(quiet, "the sender read the store");
    let mut want = vec![(pa.clone(), true), (pb.clone(), true), (stray, false)];
    want.sort();
    assert_eq!(released(&text), want, "{text}");
    assert!(listed(&a).is_empty());

    // Releasing every view through b releases a's too.
    let (qa, qb) = (take(&b, "tenant-42_x"), take(&b, "globex_x"));
    let (status, text) = send(&b, "DELETE", "/_search/point_in_time/_all", None);
    assert_eq!(status, 200, "{text}");
    let mut want = vec![(qa, true), (qb, true)];
    want.sort();
    assert_eq!(released(&text), want, "{text}");
    assert!(listed(&c).is_empty());

    // Scrolls of two clusters cleared through a third: both freed, once.
    let (sa, sb) = (scroll(&c, "tenant-42_x"), scroll(&c, "globex_x"));
    let body = serde_json::json!({ "scroll_id": [sa, sb] }).to_string();
    let (status, text) = send(&c, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["num_freed"], 2, "{text}");
    assert_eq!(json(&text)["succeeded"], true, "{text}");
    let (status, text) = send(&c, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 404, "{text}");
    assert_eq!(json(&text)["num_freed"], 0, "{text}");
    // Through a, its own scroll freed here and b's there, counted once each.
    let (sa, sb) = (scroll(&a, "tenant-42_x"), scroll(&a, "globex_x"));
    let body = serde_json::json!({ "scroll_id": [sa, sb, sa] }).to_string();
    let (status, text) = send(&a, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["num_freed"], 2, "{text}");
    let held_by_c = scroll(&a, &of_c_index);

    // With c gone, a listing fails rather than leave c's views out, and a
    // release of c's ids says they were not released.
    let pa = take(&a, "tenant-42_x");
    let own_a = oss_format::split_view_tag(&pa).0.to_owned();
    let of_c = format!("{own_a}.c");
    drop(c);
    let (status, text) = send(&a, "GET", "/_search/point_in_time/_all", None);
    assert_eq!(status, 502, "{text}");
    let (status, text) = send(&a, "DELETE", "/_search/point_in_time/_all", None);
    assert_eq!(status, 502, "{text}");
    let body = serde_json::json!({ "pit_id": [pa, of_c] }).to_string();
    let (status, text) = send(&b, "DELETE", "/_search/point_in_time", Some(&body));
    assert_eq!(status, 200, "{text}");
    let mut want = vec![(pa, true), (of_c, false)];
    want.sort();
    assert_eq!(released(&text), want, "{text}");
    // A clear asks only the clusters its scrolls name.
    let body = serde_json::json!({ "scroll_id": [scroll(&a, "globex_x")] }).to_string();
    let (status, text) = send(&a, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["num_freed"], 1, "{text}");
    // A clear of the stopped cluster's scroll alone is sent there whole and
    // answers as its forward does; split, it would answer 404.
    let body = serde_json::json!({ "scroll_id": [held_by_c] }).to_string();
    let (status, text) = send(&a, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 503, "{text}");
    // One naming the stopped cluster's scroll beside b's says not every
    // cluster answered.
    let sb = scroll(&a, "globex_x");
    let body = serde_json::json!({ "scroll_id": [sb, held_by_c] }).to_string();
    let (status, text) = send(&a, "DELETE", "/_search/scroll", Some(&body));
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["num_freed"], 1, "{text}");
    assert_eq!(json(&text)["succeeded"], false, "{text}");
    // A delete whose ids none released, one cluster not asked, answers them
    // not released, never "not found"; one naming only that cluster is its
    // forward's answer.
    let (of_b, of_c) = (format!("{own_a}.b"), format!("{own_a}.c"));
    let body = serde_json::json!({ "pit_id": [of_b, of_c] }).to_string();
    let (status, text) = send(&a, "DELETE", "/_search/point_in_time", Some(&body));
    assert_eq!(status, 200, "{text}");
    assert_eq!(released(&text), [(of_b, false), (of_c.clone(), false)]);
    let path = format!("/_search/point_in_time/{of_c}");
    let (status, text) = send(&a, "DELETE", &path, None);
    assert_eq!(status, 503, "{text}");
}
