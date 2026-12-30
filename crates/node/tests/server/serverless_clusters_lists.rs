//! docs/specs/serverless-clusters, continuation lists: a release or clear
//! naming points in time or scrolls of several serverless clusters is split
//! by cluster, and a listing of every point in time asks every cluster.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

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
    for index in ["tenant-42_x", "globex_x"] {
        let path = format!("/{index}/_bulk?refresh=true");
        let (status, text) = send(&a, "POST", &path, Some(docs));
        assert_eq!(status, 200, "{text}");
    }

    // A listing through any cluster names every cluster's views.
    let (pa, pb) = (take(&a, "tenant-42_x"), take(&a, "globex_x"));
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
    let (status, text) = send(&c, "DELETE", "/_search/point_in_time", Some(&body));
    assert_eq!(status, 200, "{text}");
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

    // With c gone, a listing fails rather than leave c's views out, and a
    // release of c's ids says they were not released.
    let pa = take(&a, "tenant-42_x");
    let (own_a, _) = oss_format::split_view_tag(&pa);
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
}
