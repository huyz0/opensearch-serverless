//! Wire checks for cluster statistics metric and node selectors.

use super::*;
use serde_json::Value;

#[test]
fn cluster_stats_route_projections_use_only_selected_held_members() {
    let r = two_nodes();
    {
        let mut members = r.fake.members.lock().expect("lock");
        members[0].held = 3;
        members[1].held = 4;
    }

    let path = "/_cluster/stats/os/nodes/_local?metric=process&nodeId=n2&timeout=5s";
    let os: Value = serde_json::from_str(&text(&r, path)).expect("cluster stats JSON");
    assert_eq!(os["_nodes"]["total"], 1);
    assert!(
        os["nodes"]["os"]["allocated_processors"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(os["nodes"].get("process").is_none(), "{os}");
    assert!(os.get("indices").is_none(), "{os}");

    let index: Value = serde_json::from_str(&text(
        &r,
        "/_cluster/stats/indices/shards/nodes/n2?index_metric=docs",
    ))
    .expect("cluster stats JSON");
    assert_eq!(index["_nodes"]["total"], 1);
    assert_eq!(index["indices"]["shards"]["total"], 4);
    assert!(index["indices"].get("docs").is_none(), "{index}");
    assert!(index.get("nodes").is_none(), "{index}");

    let query: Value = serde_json::from_str(&text(
        &r,
        "/_cluster/stats?metric=indices&index_metric=docs,docs&nodeId=nobody",
    ))
    .expect("cluster stats JSON");
    assert_eq!(query["_nodes"]["total"], 0);
    assert_eq!(query["indices"].as_object().expect("indices").len(), 2);
    assert!(query["indices"]["docs"]["count"].is_u64(), "{query}");
    assert!(query.get("status").is_none(), "{query}");

    let empty: Value = serde_json::from_str(&text(&r, "/_cluster/stats/os/nodes/nobody"))
        .expect("cluster stats JSON");
    assert_eq!(empty["_nodes"]["total"], 0);
    assert_eq!(empty["nodes"]["versions"], serde_json::json!([]));
    assert_eq!(empty["nodes"]["os"]["allocated_processors"], 0);
}

#[test]
fn cluster_stats_selector_validation_matches_stock_and_never_reads_storage() {
    let r = two_nodes();
    for (target, reason) in [
        (
            "/_cluster/stats/_all,os/nodes/_all",
            "contains _all and individual metrics [_all,os]",
        ),
        (
            "/_cluster/stats/indices/_all,docs/nodes/_all",
            "contains _all and individual index metrics [_all,docs]",
        ),
        (
            "/_cluster/stats/os/docs/nodes/_all",
            "contains index metrics [docs] but indices stats not requested",
        ),
        (
            "/_cluster/stats/osh,process,nope/nodes/_all",
            "contains unrecognized metrics: [nope], [osh] -> did you mean [os]?",
        ),
        (
            "/_cluster/stats/indices/dcos,fielddataa/nodes/_all",
            "contains unrecognized index metrics: [dcos], [fielddataa] -> did you mean [fielddata]?",
        ),
        (
            "/_cluster/stats/os/nodes/_all?timeout=hello",
            "failed to parse setting [ClusterStatsRequest.timeout] with value [hello] as a time value: unit is missing or unrecognized",
        ),
    ] {
        let (response, requests) = sent(&r, || get(&r, target));
        assert_eq!(response.status, 400, "{target}: {}", response.text());
        assert!(requests.is_empty(), "{target}: {requests:?}");
        let body: Value = serde_json::from_str(&response.text()).expect("error JSON");
        assert_eq!(body["error"]["type"], "illegal_argument_exception");
        let expected = if target.contains('?') {
            reason.to_owned()
        } else {
            format!("request [{target}] {reason}")
        };
        assert_eq!(body["error"]["reason"], expected);
        assert_eq!(body["error"]["root_cause"][0]["reason"], expected);
    }
}

#[test]
fn cluster_stats_resolves_ordered_node_selectors_over_held_leases() {
    let r = two_nodes();
    {
        let mut members = r.fake.members.lock().expect("lock");
        members[0].name = Some("worker-blue".to_owned());
        members[0].set_roles(["data", "search"].map(str::to_owned));
        members[1].name = Some("n1".to_owned());
        members[1].set_roles(["cluster_manager", "remote_cluster_client"].map(str::to_owned));
    }

    for selector in [
        "worker-*",
        "n1",
        "zo*:az*",
        "_all,cluster_manager:false",
        "_all,data:false,data:true,master:false",
    ] {
        let v = json(&r, &format!("/_cluster/stats/os/nodes/{selector}"));
        assert_eq!(v["_nodes"]["total"], 1, "{selector}: {v}");
        assert_eq!(v["nodes"]["count"]["data"], 1, "{selector}: {v}");
        assert!(
            v["nodes"]["os"]["allocated_processors"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );
        assert!(v.get("status").is_none(), "{selector}: {v}");
    }

    for selector in [
        "10.0.0.*,_local,data:false",
        "master:true",
        "_all,data:false",
    ] {
        let v = json(&r, &format!("/_cluster/stats/os/nodes/{selector}"));
        assert_eq!(v["_nodes"]["total"], 1, "{selector}: {v}");
        assert_eq!(v["nodes"]["count"]["cluster_manager"], 1, "{selector}: {v}");
        assert_eq!(
            v["nodes"]["os"]["allocated_processors"], 0,
            "{selector}: {v}"
        );
    }

    for selector in [
        "data:false,_all",
        "_all,remote_cluster_client:false",
        "work*ue,10.*.*.2",
    ] {
        let v = json(&r, &format!("/_cluster/stats/os/nodes/{selector}"));
        assert_eq!(v["_nodes"]["total"], 2, "{selector}: {v}");
    }
    let missing = json(&r, "/_cluster/stats/os/nodes/_cluster_manager");
    assert_eq!(missing["_nodes"]["total"], 0);
    let invalid = get(&r, "/_cluster/stats/os/nodes/data:maybe");
    assert_eq!(invalid.status, 400);
    let invalid: Value = serde_json::from_str(&invalid.text()).expect("error JSON");
    assert_eq!(
        invalid["error"]["reason"],
        "Failed to parse value [maybe] as only [true] or [false] are allowed."
    );
}

// docs/specs/node-stats AC-5
#[test]
fn cluster_stats_count_the_live_nodes_from_their_leases() {
    let r = two_nodes();
    {
        let mut members = r.fake.members.lock().expect("lock");
        members[0].held = 3;
        members[1].held = 4;
    }
    let v = json(&r, "/_cluster/stats");
    assert_eq!(v["_nodes"]["total"], 2, "{v}");
    assert_eq!(v["cluster_name"], "test-cluster");
    assert_eq!(v["status"], "green");
    assert_eq!(v["nodes"]["count"]["total"], 2, "{v}");
    assert_eq!(v["nodes"]["count"]["search"], 2, "{v}");
    assert_eq!(v["nodes"]["count"]["ingest"], 1, "{v}");
    assert_eq!(v["nodes"]["count"]["data"], 0, "{v}");
    assert_eq!(v["nodes"]["versions"], serde_json::json!(["3.10.0"]));
    assert_eq!(v["indices"]["shards"]["total"], 7, "{v}");
    assert_eq!(v["indices"]["count"], 0, "{v}");
    assert!(v["indices"]["docs"]["count"].is_u64(), "{v}");
    assert!(v["indices"]["store"]["size_in_bytes"].is_u64(), "{v}");
    r.fake.unreadable.store(true, Ordering::SeqCst);
    let down = get(&r, "/_cluster/stats");
    assert_eq!(down.status, 503, "{}", down.text());
}
