//! docs/specs/cat-count: `_cat/count` draws the count `_count` answers as
//! stock's one-row table, over one shard, several and several indices.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

#[test]
fn cat_count_draws_what_count_answers_in_stock_columns() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    for (index, shards) in [("events", 3), ("one", 1)] {
        let body = format!(r#"{{"settings":{{"index":{{"number_of_shards":{shards}}}}}}}"#);
        let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&body));
        assert_eq!(made.status, 200, "{}", made.text());
    }
    let mut bulk = String::new();
    for i in 0..4 {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"events\",\"_id\":\"{i}\"}}}}\n{{\"k\":\"v{}\"}}\n",
            i % 2
        ));
    }
    bulk.push_str("{\"index\":{\"_index\":\"one\",\"_id\":\"a\"}}\n{\"k\":\"v0\"}\n");
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the count answers", 40, || {
        cluster
            .call(0, "GET", "/_cat/count/events?h=count", None)
            .text()
            == "4\n"
    });
    let get = |target: &str| cluster.call(0, "GET", target, None);
    assert_eq!(get("/_cat/count/events?h=dc&q=k:v0").text(), "2\n");
    assert_eq!(get("/_cat/count/one?h=docs.count").text(), "1\n");
    assert_eq!(get("/_cat/count/events,one?h=dc").text(), "5\n");
    assert_eq!(get("/_cat/count/one?v&h=count").text(), "count\n1\n");
    let json = get("/_cat/count/one?format=json&h=count");
    assert_eq!(json.text(), r#"[{"count":"1"}]"#);
    let row = get("/_cat/count/one").text();
    let cells: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(cells.len(), 3, "{row}");
    assert!(
        cells[0].parse::<u64>().is_ok_and(|e| e > 1_700_000_000),
        "{row}"
    );
    assert_eq!(cells[1].len(), 8, "{row}");
    assert_eq!(cells[2], "1", "{row}");
    // `_count` itself answers as before.
    assert!(get("/one/_count").text().starts_with(r#"{"count":1,"#));
    assert_eq!(get("/_cat/count/missing").status, 404);
    assert_eq!(get("/_cat/count/one?s=nope").status, 400);
    assert_eq!(get("/_cat/count/one?v=1&h=dc").text(), "dc\n1\n");
    // Stock's cat count takes the `q` family alone.
    assert_eq!(get("/_cat/count/one?min_score=1").status, 400);
    let companion = get("/_cat/count/one?df=k");
    assert_eq!(companion.status, 400, "{}", companion.text());
    assert!(companion.text().contains("unrecognized parameter: [df]"));
    let with_body = cluster.call(0, "GET", "/_cat/count/one?q=k:v0", Some("{}"));
    assert_eq!(with_body.status, 400, "{}", with_body.text());
    assert!(with_body.text().contains("unrecognized parameter: [q]"));
    // A query that does not parse answers as `_count` does.
    let bad = get("/_cat/count/events?q=k:(");
    let plain = get("/events/_count?q=k:(");
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert_eq!((bad.status, bad.text()), (plain.status, plain.text()));
    assert!(get("/events/_count").text().starts_with(r#"{"count":4,"#));
    let bare = get("/_cat/count");
    assert_eq!(bare.status, 200, "{}", bare.text());
    assert_eq!(bare.text().split_whitespace().last(), Some("5"));
    assert_eq!(get("/_cat/count?h=count").text(), "5\n");
}
