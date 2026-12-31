//! Deployment-wide Count over the assembled HTTP node.

use oss_blob::{BlobStore, S3Op};
use oss_node::boot::{NodeConfig, start as boot};
use oss_testkit::TempDir;

use crate::assemble::start;
use crate::support;

#[test]
fn unscoped_count_reuses_count_and_can_select_a_named_index() {
    let dir = TempDir::new("boot-count-global");
    let root = dir.path().display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "count-node",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("configuration");
    let node = boot(&config).expect("node");
    let addr = node.addr();
    let call = |method: &str, path: &str, body: Option<&str>| {
        support::request(addr, method, path, body.map(str::as_bytes))
    };
    let map = r#"{"mappings":{"properties":{"tag":{"type":"keyword"}}}}"#;
    for index in ["logs-a", "logs-b"] {
        let made = call("PUT", &format!("/{index}"), Some(map));
        assert_eq!(made.status, 200, "{}", made.text());
        let doc = call(
            "PUT",
            &format!("/{index}/_doc/1?refresh=true"),
            Some(r#"{"tag":"yes"}"#),
        );
        assert_eq!(doc.status, 201, "{}", doc.text());
    }
    let query = r#"{"query":{"term":{"tag":"yes"}}}"#;
    for method in ["GET", "POST"] {
        let answer = call(method, "/_count", Some(query));
        assert_eq!(answer.status, 200, "{}", answer.text());
        let body: serde_json::Value = serde_json::from_slice(&answer.body).expect("response");
        assert_eq!(body["count"], 2);
        assert_eq!(body["_shards"]["total"], 2);
    }
    let expected = call("POST", "/logs-a/_count", Some(query));
    let named = call("POST", "/_count?index=logs-a", Some(query));
    assert_eq!(named.status, 200, "{}", named.text());
    assert_eq!(named.body, expected.body);

    let cat = call("GET", "/_cat/count?format=json&h=count", Some(query));
    assert_eq!(cat.status, 200, "{}", cat.text());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&cat.body).expect("table"),
        serde_json::json!([{"count":"2"}])
    );
}

#[test]
fn unscoped_count_empty_expansion_matches_stock_without_listing() {
    let (node, store) = start(128 << 20);
    let before = store.meter().count(S3Op::List);
    let root = "/_count?expand_wildcards=none";
    let empty = support::request(node.addr(), "GET", root, None);
    assert_eq!(empty.status, 200, "{}", empty.text());
    let body: serde_json::Value = serde_json::from_slice(&empty.body).expect("JSON");
    assert_eq!(body["count"], 0);
    assert_eq!(body["_shards"]["total"], 0);
    let required = support::request(
        node.addr(),
        "GET",
        &format!("{root}&allow_no_indices=false"),
        None,
    );
    assert_eq!(required.status, 404, "{}", required.text());
    let body: serde_json::Value = serde_json::from_slice(&required.body).expect("JSON");
    assert_eq!(body["error"]["type"], "index_not_found_exception");
    assert_eq!(
        body["error"]["reason"],
        "no such index [_all] and no indices exist"
    );
    assert_eq!(body["error"]["resource.type"], "index_expression");
    assert_eq!(store.meter().count(S3Op::List), before);
}

#[test]
fn unscoped_count_lists_once_on_an_empty_catalog_and_named_count_does_not_list() {
    let (node, store) = start(128 << 20);
    let before = store.meter().count(S3Op::List);
    let global = support::request(node.addr(), "GET", "/_count", None);
    assert_eq!(global.status, 200, "{}", global.text());
    assert_eq!(store.meter().count(S3Op::List) - before, 1);

    let named = support::request(node.addr(), "GET", "/_count?index=missing", None);
    assert_eq!(named.status, 404, "{}", named.text());
    assert_eq!(store.meter().count(S3Op::List) - before, 1);
}

#[test]
fn unscoped_bad_boolean_and_cat_help_never_read_the_catalog() {
    let (node, store) = start(128 << 20);
    let count = || S3Op::ALL.map(|op| store.meter().count(op));
    let before = count();
    for option in ["ignore_unavailable", "allow_no_indices", "ignore_throttled"] {
        let lookup = br#"{"query":{"terms":{"tag":{"index":"never-read","id":"1","path":"tag"}}}}"#;
        let invalid = support::request(
            node.addr(),
            "POST",
            &format!("/_count?{option}=maybe"),
            Some(lookup),
        );
        assert_eq!(invalid.status, 400, "{}", invalid.text());
        let denied: serde_json::Value = serde_json::from_slice(&invalid.body).expect("error");
        let reason = format!("Could not convert [{option}] to boolean");
        assert_eq!(denied["error"]["reason"], reason);
        assert_eq!(denied["error"]["root_cause"][0]["reason"], reason);
        assert_eq!(
            denied["error"]["caused_by"]["reason"],
            "Failed to parse value [maybe] as only [true] or [false] are allowed."
        );
    }

    for invalid_option in [
        "expand_wildcards=open,,closed",
        "expand_wildcards=,open",
        "ignore_unavailable=%C2%A0",
    ] {
        let response = support::request(
            node.addr(),
            "GET",
            &format!("/_count?{invalid_option}"),
            None,
        );
        assert_eq!(
            response.status,
            400,
            "{invalid_option}: {}",
            response.text()
        );
    }

    let help = support::request(
        node.addr(),
        "GET",
        "/_cat/count?help=true&format=json",
        None,
    );
    assert_eq!(help.status, 200, "{}", help.text());
    assert_eq!(
        help.header("Content-Type"),
        Some("text/plain; charset=UTF-8")
    );
    assert_eq!(
        help.text(),
        concat!(
            "epoch     | t,time                  | seconds since 1970-01-01 00:00:00\n",
            "timestamp | ts,hms,hhmmss           | time in HH:MM:SS                 \n",
            "count     | dc,docs.count,docsCount | the document count               \n",
        )
    );

    let ignored = support::request(node.addr(), "GET", "/_cat/count?help=true&q=foo", None);
    assert_eq!(ignored.status, 400, "{}", ignored.text());
    let error: serde_json::Value = serde_json::from_slice(&ignored.body).expect("error");
    assert_eq!(
        error["error"]["reason"],
        "request [/_cat/count] contains unrecognized parameter: [q]"
    );
    assert_eq!(count(), before);
}

#[test]
fn an_empty_root_count_reports_a_null_cutoff_result() {
    let (node, store) = start(128 << 20);
    let before = store.meter().count(S3Op::List);
    let result = support::request(
        node.addr(),
        "GET",
        "/_count?expand_wildcards=none&terminate_after=1",
        None,
    );
    assert_eq!(result.status, 200, "{}", result.text());
    let body: serde_json::Value = serde_json::from_str(&result.text()).expect("count JSON");
    assert_eq!(body["count"], 0);
    assert_eq!(body["_shards"]["total"], 0);
    assert!(
        body.as_object()
            .expect("body")
            .contains_key("terminated_early")
    );
    assert!(body["terminated_early"].is_null(), "{body}");
    assert_eq!(store.meter().count(S3Op::List), before);
}
