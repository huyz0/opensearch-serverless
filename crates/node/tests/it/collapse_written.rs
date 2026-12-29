//! docs/specs/search-collapse: `collapse` with `inner_hits` over an index
//! written through the node, whose documents may lack the collapse field
//! and hold nested objects, which the compat index has neither of.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

fn search(cluster: &Cluster, body: &str) -> (u16, String) {
    let r = cluster.call(0, "POST", "/posts/_search", Some(body));
    (r.status, r.text())
}

fn ids(body: &str) -> Vec<String> {
    body.split(r#""_id":""#)
        .skip(1)
        .map(|s| s[..s.find('"').expect("id")].to_owned())
        .collect()
}

// AC-8
#[test]
fn the_group_without_a_value_expands_to_its_own_documents_and_no_nested_one() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let mapping = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"title":{"type":"keyword"},"tag":{"type":"keyword"},"comments":{"type":"nested","properties":{"who":{"type":"keyword"}}}}}}"#;
    let made = cluster.call(0, "PUT", "/posts", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    // Documents 3 and 4 have no tag; 1 and 3 hold nested comments, which have none either.
    let docs = [
        r#"{"title":"t1","tag":"a","comments":[{"who":"ann"},{"who":"bob"}]}"#,
        r#"{"title":"t2","tag":"a"}"#,
        r#"{"title":"t3","comments":[{"who":"ann"},{"who":"cid"}]}"#,
        r#"{"title":"t4"}"#,
        r#"{"title":"t5","tag":"b"}"#,
    ];
    let mut lines = Vec::new();
    for (i, doc) in docs.iter().enumerate() {
        lines.push(format!(
            r#"{{"index":{{"_index":"posts","_id":"{}"}}}}"#,
            i + 1
        ));
        lines.push((*doc).to_owned());
    }
    let r = cluster.call(
        0,
        "POST",
        "/_bulk?refresh=true",
        Some(&(lines.join("\n") + "\n")),
    );
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("every document is searchable", 60, || {
        search(&cluster, r#"{"size":0,"track_total_hits":true}"#)
            .1
            .contains(r#""value":5"#)
    });

    let (status, body) = search(
        &cluster,
        r#"{"query":{"match_all":{}},"_source":false,"collapse":{"field":"tag","inner_hits":{"name":"all","size":5,"sort":["title"],"_source":false}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    // Each group's hit, then its documents by title: the tagless group holds 3 and 4 only.
    assert_eq!(
        ids(&body),
        ["1", "1", "2", "3", "3", "4", "5", "5"],
        "{body}"
    );
    assert!(
        body.contains(r#""all":{"hits":{"total":{"value":2,"relation":"eq"},"max_score":null,"hits":[{"_index":"posts","_id":"3","_score":null,"sort":["t3"]},{"_index":"posts","_id":"4","_score":null,"sort":["t4"]}]}}"#),
        "{body}"
    );
    // A nested query's inner hits beside them are refused.
    let (status, body) = search(
        &cluster,
        r#"{"query":{"nested":{"path":"comments","query":{"term":{"comments.who":"ann"}},"inner_hits":{}}},"collapse":{"field":"tag","inner_hits":{"name":"n"}}}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("[inner_hits] of a nested query beside a [collapse] with [inner_hits]"),
        "{body}"
    );
    // A nested query alone still groups its parents: 1 (tag a) and 3 (no tag).
    let (status, body) = search(
        &cluster,
        r#"{"query":{"nested":{"path":"comments","query":{"term":{"comments.who":"ann"}}}},"_source":false,"collapse":{"field":"tag","inner_hits":{"name":"n","_source":false}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["1", "1", "3", "3"], "{body}");
}
