//! docs/specs/termvectors: `_termvectors` computes a document's terms,
//! positions and offsets from its source on its routed shard, with the
//! shard's statistics, for a stored or an artificial document, and makes no
//! store request a call once the shard is open.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use oss_blob::S3Op;
use serde_json::{Value, json};
use suite_rig::{Cluster, wait_for};

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(
        0,
        "PUT",
        "/docs",
        Some(r#"{"settings":{"index":{"number_of_shards":2}},"mappings":{"properties":{"t":{"type":"text"},"k":{"type":"keyword"},"n":{"type":"long"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let mut bulk = String::new();
    for (id, text) in [
        ("a", "the quick fox, the end"),
        ("b", "lazy fox"),
        ("c", "quick"),
    ] {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"docs\",\"_id\":\"{id}\"}}}}\n{{\"t\":\"{text}\",\"k\":\"K1\",\"n\":1}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the documents are searchable", 40, || {
        cluster
            .call(0, "GET", "/docs/_count", None)
            .text()
            .starts_with(r#"{"count":3,"#)
    });
    cluster
}

#[test]
fn a_documents_vectors_are_its_analyzed_source_with_the_shards_statistics() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let got = call(
        "GET",
        "/docs/_termvectors/a?fields=t&term_statistics=true",
        None,
    );
    assert_eq!(got.status, 200, "{}", got.text());
    let v = json_of(&got.text());
    assert_eq!(
        (v["_index"].as_str(), v["_id"].as_str()),
        (Some("docs"), Some("a"))
    );
    assert_eq!(
        (v["found"].as_bool(), v["_version"].as_i64()),
        (Some(true), Some(1)),
        "{v}"
    );
    let t = &v["term_vectors"]["t"];
    let terms: Vec<&String> = t["terms"].as_object().expect("terms").keys().collect();
    assert_eq!(terms, ["end", "fox", "quick", "the"], "{v}");
    assert_eq!(
        t["terms"]["the"]["tokens"],
        json!([
            {"position": 0, "start_offset": 0, "end_offset": 3},
            {"position": 3, "start_offset": 15, "end_offset": 18},
        ])
    );
    assert_eq!(t["terms"]["the"]["term_freq"], 2);
    // The shard's statistics: a field's over the documents its shard holds,
    // never more than all three.
    let docs = t["field_statistics"]["doc_count"]
        .as_i64()
        .expect("doc_count");
    assert!((1..=3).contains(&docs), "{v}");
    assert!(
        t["terms"]["fox"]["doc_freq"].as_i64().expect("doc_freq") >= 1,
        "{v}"
    );
    // Every field that indexes terms by default; a keyword is one term.
    let all = json_of(&call("GET", "/docs/_termvectors/a", None).text());
    let fields: Vec<&String> = all["term_vectors"]
        .as_object()
        .expect("fields")
        .keys()
        .collect();
    // Only string fields have vectors, as stock's: a long has none.
    assert_eq!(fields, ["k", "t"], "{all}");
    assert_eq!(
        all["term_vectors"]["k"]["terms"]["K1"],
        json!({"term_freq": 1, "tokens": [{"position": 0, "start_offset": 0, "end_offset": 2}]}),
        "{all}"
    );
    assert!(
        all["term_vectors"]["t"]["terms"]["the"]
            .get("doc_freq")
            .is_none(),
        "{all}"
    );
    // Positions and offsets can be left out, and so can the field statistics.
    let bare = json_of(
        &call(
            "POST",
            "/docs/_termvectors/a",
            Some(r#"{"fields":["t"],"positions":false,"offsets":false,"field_statistics":false}"#),
        )
        .text(),
    );
    assert_eq!(
        bare["term_vectors"]["t"],
        json!({"terms": {
            "end": {"term_freq": 1}, "fox": {"term_freq": 1},
            "quick": {"term_freq": 1}, "the": {"term_freq": 2},
        }})
    );
    // A missing document is found false, as stock answers it.
    let missing = json_of(&call("GET", "/docs/_termvectors/zz", None).text());
    assert_eq!(
        (missing["found"].as_bool(), missing["_version"].as_i64()),
        (Some(false), Some(0)),
        "{missing}"
    );
    assert!(missing.get("term_vectors").is_none(), "{missing}");
}

#[test]
fn an_artificial_document_is_analyzed_and_what_is_not_served_is_refused() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let given = call(
        "POST",
        "/docs/_termvectors",
        Some(r#"{"doc":{"t":"Brown fox"},"fields":["t"]}"#),
    );
    assert_eq!(given.status, 200, "{}", given.text());
    let v = json_of(&given.text());
    assert_eq!(
        (v["found"].as_bool(), v["_version"].as_i64()),
        (Some(true), Some(0)),
        "{v}"
    );
    assert!(v.get("_id").is_none(), "{v}");
    let terms: Vec<&String> = v["term_vectors"]["t"]["terms"]
        .as_object()
        .expect("terms")
        .keys()
        .collect();
    assert_eq!(terms, ["brown", "fox"]);
    for (body, words) in [
        (
            r#"{"doc":{"t":"x"},"filter":{"max_num_terms":1}}"#,
            "[filter]",
        ),
        (
            r#"{"doc":{"t":"x"},"per_field_analyzer":{"t":"keyword"}}"#,
            "[per_field_analyzer]",
        ),
        (r#"{"doc":{"n":"not a number"}}"#, "n"),
        (r#"{"fields":["t"]}"#, "by id"),
    ] {
        let refused = call("POST", "/docs/_termvectors", Some(body));
        assert_eq!(refused.status, 400, "{body}: {}", refused.text());
        assert!(refused.text().contains(words), "{body}: {}", refused.text());
    }
    let long = "w ".repeat(10_001);
    let past = call(
        "POST",
        "/docs/_termvectors",
        Some(&format!(r#"{{"doc":{{"t":"{long}"}}}}"#)),
    );
    assert_eq!(past.status, 400, "{}", past.text());
    assert!(past.text().contains("10000 tokens"), "{}", past.text());
}

#[test]
fn a_call_on_an_open_shard_makes_no_store_request() {
    let cluster = cluster();
    // The first calls open both shards.
    for id in ["a", "b", "c"] {
        let r = cluster.call(0, "GET", &format!("/docs/_termvectors/{id}"), None);
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let before = S3Op::ALL.map(|op| cluster.sent(op));
    let calls = 60;
    for n in 0..calls {
        let id = ["a", "b", "c"][n % 3];
        let r = cluster.call(0, "GET", &format!("/docs/_termvectors/{id}"), None);
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let sent: Vec<(S3Op, u64)> = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, cluster.sent(*op).saturating_sub(b)))
        .collect();
    // Only the node's own lease and membership traffic runs meanwhile: far
    // fewer requests than calls, none a LIST.
    let total: u64 = sent.iter().map(|(_, n)| n).sum();
    assert!(total < 20, "{calls} calls sent {sent:?}");
    assert!(
        sent.iter().all(|(op, n)| *op != S3Op::List || *n == 0),
        "{sent:?}"
    );
}

// docs/specs/mtermvectors AC-1 to AC-4
#[test]
fn a_multi_term_vectors_answers_each_item_as_term_vectors_answers_it() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let one =
        |id: &str| json_of(&call("GET", &format!("/docs/_termvectors/{id}?fields=t"), None).text());
    let got = call(
        "POST",
        "/docs/_mtermvectors",
        Some(
            r#"{"docs":[{"_id":"a","fields":["t"]},{"_index":"docs","_id":"b","fields":["t"]},{"doc":{"t":"Brown fox"},"fields":["t"]}]}"#,
        ),
    );
    assert_eq!(got.status, 200, "{}", got.text());
    let v = json_of(&got.text());
    let docs = v["docs"].as_array().expect("docs");
    assert_eq!(docs.len(), 3, "{v}");
    for (item, id) in docs.iter().zip(["a", "b"]) {
        let single = one(id);
        assert_eq!(item["_id"], id, "{v}");
        assert_eq!(item["_index"], "docs", "{v}");
        assert_eq!(item["found"], true, "{v}");
        assert_eq!(item["term_vectors"], single["term_vectors"], "{v}");
    }
    let terms: Vec<&String> = docs[2]["term_vectors"]["t"]["terms"]
        .as_object()
        .expect("terms")
        .keys()
        .collect();
    assert_eq!(terms, ["brown", "fox"], "{v}");

    // AC-2: ids, from the body or the URL, with shared options.
    for (target, body) in [
        (
            "/docs/_mtermvectors",
            Some(r#"{"ids":["a","c"],"parameters":{"fields":["t"],"positions":false}}"#),
        ),
        ("/docs/_mtermvectors?ids=a,c&fields=t&positions=false", None),
    ] {
        let got = call("POST", target, body);
        assert_eq!(got.status, 200, "{target}: {}", got.text());
        let v = json_of(&got.text());
        let ids: Vec<&str> = v["docs"]
            .as_array()
            .expect("docs")
            .iter()
            .map(|d| d["_id"].as_str().expect("id"))
            .collect();
        assert_eq!(ids, ["a", "c"], "{v}");
        assert_eq!(
            v["docs"][1]["term_vectors"]["t"]["terms"]["quick"]["tokens"],
            json!([{"start_offset": 0, "end_offset": 5}]),
            "{target}: {v}"
        );
        assert!(
            v["docs"][0]["term_vectors"].get("k").is_none(),
            "{target}: {v}"
        );
    }

    // AC-3: one item's failure is its own.
    let mixed = call(
        "POST",
        "/_mtermvectors",
        Some(
            r#"{"docs":[{"_index":"nosuch","_id":"a"},{"_index":"docs","_id":"zz"},{"_index":"docs","_id":"c"},{"_index":"nosuch","doc":{"t":"x"}}]}"#,
        ),
    );
    assert_eq!(mixed.status, 200, "{}", mixed.text());
    let m = json_of(&mixed.text());
    assert_eq!(
        (
            m["docs"][0]["_index"].as_str(),
            m["docs"][0]["_id"].as_str()
        ),
        (Some("nosuch"), Some("a")),
        "{m}"
    );
    assert_eq!(
        m["docs"][0]["error"]["type"], "index_not_found_exception",
        "{m}"
    );
    assert_eq!(m["docs"][1]["found"], false, "{m}");
    assert_eq!(m["docs"][2]["found"], true, "{m}");
    assert!(m["docs"][3]["_id"].is_null(), "{m}");
    assert!(
        m["docs"][3].get("_id").is_some(),
        "stock writes a null id: {m}"
    );

    // AC-4: what stock's validation refuses, and the cap.
    let many = format!(
        r#"{{"ids":[{}]}}"#,
        (0..101)
            .map(|i| format!("\"{i}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    for (target, body) in [
        ("/docs/_mtermvectors", "{}"),
        ("/_mtermvectors", r#"{"docs":[{"_id":"a"}]}"#),
        ("/docs/_mtermvectors", r#"{"docs":[{"fields":["t"]}]}"#),
        ("/docs/_mtermvectors", r#"{"docs":[{"_id":"a"}],"other":1}"#),
        (
            "/docs/_mtermvectors",
            r#"{"docs":[{"_id":"a","doc":{"t":"x"}}]}"#,
        ),
        ("/docs/_mtermvectors", many.as_str()),
    ] {
        let refused = call("POST", target, Some(body));
        assert_eq!(refused.status, 400, "{target} {body}: {}", refused.text());
    }
}

// docs/specs/mtermvectors AC-5
#[test]
fn a_multi_term_vectors_on_open_shards_makes_no_store_request() {
    let cluster = cluster();
    let body = r#"{"ids":["a","b","c"]}"#;
    let r = cluster.call(0, "POST", "/docs/_mtermvectors", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let before = S3Op::ALL.map(|op| cluster.sent(op));
    for _ in 0..20 {
        let r = cluster.call(0, "POST", "/docs/_mtermvectors", Some(body));
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(json_of(&r.text())["docs"][2]["found"], true);
    }
    let sent: Vec<(S3Op, u64)> = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, cluster.sent(*op).saturating_sub(b)))
        .collect();
    let total: u64 = sent.iter().map(|(_, n)| n).sum();
    assert!(total < 20, "20 calls sent {sent:?}");
    assert!(
        sent.iter().all(|(op, n)| *op != S3Op::List || *n == 0),
        "{sent:?}"
    );
}
