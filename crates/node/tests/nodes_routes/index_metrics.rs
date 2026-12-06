use super::*;

#[test]
fn node_stats_index_metrics_work_in_the_path_and_query() {
    let r = two_nodes();
    for target in [
        "/_nodes/stats/indices/docs",
        "/_nodes/_local/stats/indices/docs",
        "/_nodes/stats/indices?index_metric=docs",
        "/_nodes/stats?metric=indices&index_metric=docs",
        "/_nodes/stats/indices/docs?index_metric=store",
    ] {
        let got = json(&r, target);
        assert_eq!(got["_nodes"]["total"], 1);
        let node = &got["nodes"]["n1"];
        assert_eq!(node["indices"]["docs"]["count"], 0);
        assert!(node["indices"].get("store").is_none(), "{node}");
        assert!(node.get("os").is_none(), "{node}");
    }

    let subset = json(&r, "/_nodes/_local/stats/indices,os/merge,%20store%20");
    let node = &subset["nodes"]["n1"];
    assert_eq!(node["indices"]["merges"]["current"], 0);
    assert_eq!(node["indices"]["store"]["size_in_bytes"], 0);
    assert!(node["indices"].get("docs").is_none(), "{node}");
    assert!(node.get("os").is_some(), "{node}");
    let all = json(&r, "/_nodes/stats/indices/_all");
    assert!(all["nodes"]["n1"]["indices"].get("recovery").is_some());
    let same_name = json(&r, "/_nodes/stats/stats/os");
    assert_eq!(same_name["_nodes"]["total"], 0);
    let none = json(
        &r,
        "/_nodes/stats?nodeId=missing&metric=indices&index_metric=docs",
    );
    assert_eq!(none["_nodes"]["total"], 0);
    assert_eq!(none["nodes"], serde_json::json!({}));
}

#[test]
fn invalid_node_index_metrics_use_stock_errors_without_store_reads() {
    let r = two_nodes();
    for (target, reason) in [
        (
            "/_nodes/stats/jvm/docs",
            "contains index metrics [docs] but indices stats not requested",
        ),
        (
            "/_nodes/stats/_all/docs",
            "contains index metrics [docs] but all stats requested",
        ),
        (
            "/_nodes/stats/_all,indices/docs",
            "contains _all and individual metrics [_all,indices]",
        ),
        (
            "/_nodes/stats/indices/dooc,store",
            "contains unrecognized index metric: [dooc]",
        ),
        (
            "/_nodes/stats/indices/doc",
            "contains unrecognized index metric: [doc] -> did you mean [docs]?",
        ),
        (
            "/_nodes/stats/sript",
            "contains unrecognized metric: [sript] -> did you mean [script]?",
        ),
        (
            "/_nodes/stats/indices/_all,docs",
            "contains unrecognized index metric: [_all]",
        ),
        (
            "/_nodes/stats/caches/invalid",
            "contains unrecognized cache type: [invalid]",
        ),
    ] {
        let (reply, operations) = sent(&r, || get(&r, target));
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        assert!(operations.is_empty(), "{operations:?}");
        let body: serde_json::Value = serde_json::from_str(&reply.text()).expect("JSON");
        assert_eq!(body["error"]["type"], "illegal_argument_exception");
        assert_eq!(
            body["error"]["reason"],
            format!("request [{target}] {reason}")
        );
    }
}

#[test]
fn node_stats_keeps_stock_sections_and_validates_selected_options() {
    let r = two_nodes();
    let matched = json(&r, "/_nodes/stats/indices,native_memory/docs");
    let node = &matched["nodes"]["n1"];
    let fields = node["indices"].as_object().expect("indices stats");
    assert_eq!(fields.len(), 2);
    assert!(fields["docs"]["count"].is_u64());
    assert_eq!(
        fields["status_counter"],
        serde_json::json!({
            "doc_status":{"success":0,"user_error":0,"system_failure":0},
            "search_response_status":{"success":0,"user_error":0,"system_failure":0}
        })
    );
    assert!(node["native_memory"]["total_estimated_bytes"].is_u64());

    let cache = json(&r, "/_nodes/stats/caches/request_cache");
    assert_eq!(
        cache["nodes"]["n1"]["caches"],
        serde_json::json!({
            "request_cache":{
                "size_in_bytes":0,"evictions":0,"hit_count":0,"miss_count":0,
                "item_count":0,"store_name":"none"
            }
        })
    );
    for (target, expected) in [
        (
            "/_nodes/stats/indices/%20doc%20",
            "request [/_nodes/stats/indices/ doc ] contains unrecognized index metric: [doc] -> did you mean [docs]?",
        ),
        (
            "/_nodes/stats/indices/docs?include_segment_file_sizes=true",
            "request [/_nodes/stats/indices/docs] contains unrecognized parameter: [include_segment_file_sizes]",
        ),
        (
            "/_nodes/stats/indices/segments?include_segment_file_sizes=bogus",
            "Failed to parse value [bogus] as only [true] or [false] are allowed.",
        ),
    ] {
        let (reply, store) = sent(&r, || get(&r, target));
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        assert!(store.is_empty(), "{store:?}");
        let body: serde_json::Value = serde_json::from_str(&reply.text()).expect("JSON");
        assert_eq!(body["error"]["reason"], expected);
    }
}

#[test]
fn all_combined_flags_empty_submetrics_and_default_nodes_follow_stock() {
    let r = two_nodes();
    let all = json(&r, "/_nodes/stats/indices,caches/_all");
    let node = &all["nodes"]["n1"];
    assert!(node["caches"].get("request_cache").is_some(), "{node}");
    assert!(node["indices"].get("request_cache").is_some(), "{node}");
    let none = json(&r, "/_nodes/stats/indices?index_metric=");
    assert!(none["nodes"]["n1"].get("indices").is_none(), "{none}");
    for node_id in ["", ",,"] {
        let reply = json(
            &r,
            &format!("/_nodes/stats?nodeId={node_id}&metric=indices&index_metric=docs"),
        );
        assert_eq!(reply["_nodes"]["total"], 1, "{reply}");
        assert!(
            reply["nodes"]["n1"]["indices"].get("docs").is_some(),
            "{reply}"
        );
    }
}

#[test]
fn node_stats_filter_by_metric_and_refuse_a_peer() {
    let r = two_nodes();
    let two = json(&r, "/_nodes/stats/jvm,os");
    let n1 = two["nodes"]["n1"].as_object().expect("n1");
    assert!(n1.contains_key("jvm") && n1.contains_key("os"), "{two}");
    assert!(
        !n1.contains_key("indices") && !n1.contains_key("process"),
        "{two}"
    );
    let local = json(&r, "/_nodes/_local/stats/process");
    assert!(local["nodes"]["n1"]["process"].is_object(), "{local}");
    assert!(local["nodes"]["n1"].get("jvm").is_none(), "{local}");
    let bad = get(&r, "/_nodes/_local/stats/nope");
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("unrecognized metric"), "{}", bad.text());
    let none = json(&r, "/_nodes/nosuch/stats");
    assert_eq!(none["_nodes"]["total"], 0);
    assert_eq!(none["nodes"], serde_json::json!({}));
    let peer = get(&r, "/_nodes/n2/stats");
    assert_eq!(peer.status, 501, "{}", peer.text());
    assert!(
        peer.text().contains("_nodes/_local/stats"),
        "{}",
        peer.text()
    );
}
