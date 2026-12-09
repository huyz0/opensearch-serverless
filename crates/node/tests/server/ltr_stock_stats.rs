//! docs/specs/ltr-stock-stats: the stock plugin's stats routes and `_cachestats`.

use oss_reader::ltr::models::Models;

use super::{call, gets, rig, seed};

// docs/specs/ltr-stock-stats AC-1, AC-2, AC-3, AC-4
#[test]
fn the_stock_stats_routes_and_cachestats_answer_in_the_plugins_shapes() {
    let r = rig(8 << 20);
    seed(&r);
    let json = |target: &str, status: u16| -> serde_json::Value {
        let reply = call(&r, "GET", target, None);
        assert_eq!(reply.status, status, "{target}: {}", reply.text());
        serde_json::from_str(&reply.text()).expect("json")
    };
    let empty = json("/_ltr/_cachestats", 200);
    assert_eq!(empty["stores"], serde_json::json!({}));
    assert_eq!(
        empty["all"]["total"],
        serde_json::json!({"ram": 0, "count": 0})
    );
    r.models.resolve(None, "m").expect("resolves");
    r.models.feature_set(None, "fs").expect("resolves");
    let before = gets(&r);
    let held = json("/_ltr/_cachestats", 200);
    assert_eq!(held["all"]["models"]["count"], 1);
    assert_eq!(held["all"]["featuresets"]["count"], 1);
    assert_eq!(held["all"]["total"]["count"], 2);
    let ram = |k: &str| held["all"][k]["ram"].as_u64().expect("ram");
    assert!(ram("models") > 0 && ram("featuresets") > 0);
    assert_eq!(ram("total"), ram("models") + ram("featuresets"));
    let stock = json("/_plugins/_ltr/stats/cache", 200);
    assert_eq!(
        stock["nodes"]["n1"]["cache"]["model"]["memory_usage_in_bytes"].as_u64(),
        Some(ram("models"))
    );
    assert_eq!(
        stock["nodes"]["n1"]["cache"]["featureset"]["entry_count"],
        held["all"]["featuresets"]["count"]
    );
    json("/_plugins/_ltr/stats/status", 200);
    assert_eq!(
        gets(&r),
        before,
        "cache and cluster-status stats read no store"
    );
    assert_eq!(held["all"]["total"], held["stores"][".ltrstore"]["total"]);
    assert_eq!(
        held["all"]["features"],
        serde_json::json!({"ram": 0, "count": 0})
    );
    assert_eq!(held["nodes"]["n1"]["stats"], held["all"]);
    assert_eq!(held["cluster_name"], "opensearch");
    // the stock stats: cluster stats beside node stats, a stat list, a node filter
    let all = json("/_plugins/_ltr/stats", 200);
    assert_eq!(all["stores"][".ltrstore"]["model_count"], 1);
    assert_eq!(all["_nodes"]["total"], 1);
    assert_eq!(all["cluster_name"], "opensearch");
    assert_eq!(all["nodes"]["n1"]["cache"]["model"]["entry_count"], 1);
    let only = json("/_plugins/_ltr/stats/status,request_total_count", 200);
    assert_eq!(only["status"], "green");
    assert!(only.get("stores").is_none());
    assert_eq!(only["nodes"]["n1"]["request_total_count"], 2);
    assert!(only["nodes"]["n1"].get("cache").is_none());
    let cluster_only = json("/_plugins/_ltr/stats/status", 200);
    assert_eq!(cluster_only["nodes"]["n1"], serde_json::json!({}));
    for node in ["n1", "_local", "_all", "n1,other"] {
        let answer = json(&format!("/_plugins/_ltr/{node}/stats/cache"), 200);
        assert_eq!(answer["_nodes"]["total"], 1, "{node}");
        assert!(answer["nodes"]["n1"]["cache"].is_object(), "{node}");
    }
    let none = json("/_plugins/_ltr/nobody/stats", 200);
    assert_eq!(none["_nodes"]["total"], 0);
    assert_eq!(none["nodes"], serde_json::json!({}));
    assert_eq!(none["status"], "green");
    let bad = json("/_plugins/_ltr/stats/bogus", 400);
    assert_eq!(
        bad["error"]["reason"],
        "request [/_plugins/_ltr/stats/bogus] contains unrecognized stat: [bogus] -> did you mean [bogus]?"
    );
}

// docs/specs/ltr-stock-stats AC-2: the stats routes do not take the object routes
#[test]
fn objects_named_stats_are_still_reached_by_their_own_routes() {
    let r = rig(8 << 20);
    seed(&r);
    let set = r#"{"featureset":{"features":[{"name":"a","template":{"match_all":{}}}]}}"#;
    for root in ["/_ltr", "/_plugins/_ltr"] {
        let put = call(&r, "PUT", &format!("{root}/_featureset/stats"), Some(set));
        assert!(put.status == 201 || put.status == 200, "{}", put.text());
        let got = call(&r, "GET", &format!("{root}/_featureset/stats"), None);
        assert_eq!(got.status, 200, "{root}: {}", got.text());
        assert!(got.text().contains("\"found\":true"), "{}", got.text());
    }
}

// docs/specs/ltr-stock-parity AC-2
#[test]
fn the_opendistro_root_serves_the_store_routes() {
    let r = rig(8 << 20);
    seed(&r);
    for path in ["/_ltr/_featureset/fs", "/_opendistro/_ltr/_featureset/fs"] {
        let reply = call(&r, "GET", path, None);
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
    }
    let stats = call(&r, "GET", "/_opendistro/_ltr/_stats", None);
    assert_eq!(stats.status, 200, "{}", stats.text());
}

// docs/specs/ltr-stock-parity AC-3
#[test]
fn a_derived_expression_feature_is_checked_against_the_set_at_put() {
    let r = rig(8 << 20);
    seed(&r);
    let set = |template: &str, params: &str| {
        format!(
            r#"{{"featureset":{{"features":[
  {{"name":"a","template":{{"match_all":{{}}}}}},
  {{"name":"d","params":{params},"template_language":"derived_expression","template":"{template}"}}]}}}}"#
        )
    };
    let ok = call(
        &r,
        "PUT",
        "/_ltr/_featureset/dset",
        Some(&set("a * 2 + w", r#"["w"]"#)),
    );
    assert!(ok.status == 200 || ok.status == 201, "{}", ok.text());
    let got = call(&r, "GET", "/_ltr/_featureset/dset", None).text();
    assert!(got.contains("derived_expression"), "{got}");
    for (template, params) in [("a * nope", "[]"), ("a +", "[]"), ("a + w", r#"["w","a"]"#)] {
        let bad = call(
            &r,
            "PUT",
            "/_ltr/_featureset/dbad",
            Some(&set(template, params)),
        );
        assert_eq!(bad.status, 400, "{template}: {}", bad.text());
    }
}

// docs/specs/ltr-stock-parity AC-4
#[test]
fn a_script_feature_is_checked_at_put() {
    let r = rig(8 << 20);
    seed(&r);
    let set = |source: &str| {
        format!(
            r#"{{"featureset":{{"features":[{{"name":"s","params":["w"],"template_language":"script_feature","template":{{"lang":"painless","source":"{source}"}}}}]}}}}"#
        )
    };
    let ok = call(
        &r,
        "PUT",
        "/_ltr/_featureset/sset",
        Some(&set("params.w * 2")),
    );
    assert!(ok.status == 200 || ok.status == 201, "{}", ok.text());
    let bad = call(
        &r,
        "PUT",
        "/_ltr/_featureset/sbad",
        Some(&set("params.feature_vector.size()")),
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
}

// docs/specs/ltr-stock-parity AC-3
#[test]
fn a_standalone_derived_feature_joins_a_set_that_names_its_variables() {
    let r = rig(8 << 20);
    seed(&r);
    let feature =
        r#"{"feature":{"params":[],"template_language":"derived_expression","template":"a * 2"}}"#;
    let put = call(&r, "PUT", "/_ltr/_feature/dd", Some(feature));
    assert!(put.status == 200 || put.status == 201, "{}", put.text());
    let base = r#"{"featureset":{"features":[{"name":"a","template":{"match_all":{}}}]}}"#;
    call(&r, "PUT", "/_ltr/_featureset/dset2", Some(base));
    let add = call(&r, "POST", "/_ltr/_featureset/dset2/_addfeatures/dd", None);
    assert_eq!(add.status, 200, "{}", add.text());
    // a set that lacks the variable refuses it
    call(
        &r,
        "PUT",
        "/_ltr/_featureset/dset3",
        Some(r#"{"featureset":{"features":[{"name":"b","template":{"match_all":{}}}]}}"#),
    );
    let bad = call(&r, "POST", "/_ltr/_featureset/dset3/_addfeatures/dd", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
}

// docs/specs/ltr-stock-parity AC-5
#[test]
fn a_validation_block_is_checked_without_a_search() {
    let r = rig(8 << 20);
    seed(&r);
    let put = |validation: &str| {
        let body = format!(
            r#"{{"validation":{validation},"featureset":{{"features":[{{"name":"t","params":["q"],"template":{{"match":{{"title":"{{{{q}}}}"}}}}}}]}}}}"#
        );
        call(&r, "PUT", "/_ltr/_featureset/vset", Some(&body)).status
    };
    assert!([200, 201].contains(&put(r#"{"params":{"q":"rambo"},"index":"imdb"}"#)));
    assert_eq!(put(r#"{"params":{},"index":"imdb"}"#), 400);
    assert_eq!(put(r#"{"index":"imdb"}"#), 400);
}
