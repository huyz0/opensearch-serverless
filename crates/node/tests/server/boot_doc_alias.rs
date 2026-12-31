//! docs/specs/doc-writes-on-alias: a booted node writes, reads, updates and
//! deletes documents through an alias, as Dashboards' saved objects do.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

use crate::support;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_INDEX_TEMPLATES" => "true",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, Value) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// Makes `indexes` and the aliases `actions` names.
fn made(node: &Node, indexes: &[&str], actions: &str) {
    for index in indexes {
        let (status, body) = call(node, "PUT", &format!("/{index}"), None);
        assert_eq!(status, 200, "{index}: {body}");
    }
    let (status, body) = call(node, "POST", "/_aliases", Some(actions));
    assert_eq!(status, 200, "{body}");
}

const KIBANA: &str = r#"{"actions":[{"add":{"index":".kibana_1","alias":".kibana"}}]}"#;

// AC-1, AC-2
#[test]
fn documents_are_written_and_read_through_an_alias_of_one_index() {
    let dir = TempDir::new("boot-doc-alias-write");
    let node = boot(dir.path());
    made(&node, &[".kibana_1"], KIBANA);
    for (method, target) in [
        ("PUT", "/.kibana/_doc/config:1?op_type=create&refresh=true"),
        ("PUT", "/.kibana/_create/config:2?refresh=true"),
        ("POST", "/.kibana/_doc?refresh=true"),
    ] {
        let (status, body) = call(&node, method, target, Some(r#"{"type":"config"}"#));
        assert_eq!(status, 201, "{target}: {body}");
        assert_eq!(body["_index"], ".kibana_1", "{target}: {body}");
    }
    let bulk = "{\"create\":{\"_id\":\"b:1\"}}\n{\"type\":\"b\"}\n{\"index\":{\"_index\":\".kibana\",\"_id\":\"b:2\"}}\n{\"type\":\"b\"}\n";
    let (status, body) = call(&node, "POST", "/.kibana/_bulk?refresh=true", Some(bulk));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["errors"], false, "{body}");
    for item in body["items"].as_array().expect("items") {
        let (_, item) = item.as_object().expect("one").iter().next().expect("kind");
        assert_eq!(item["_index"], ".kibana_1", "{body}");
    }
    let (_, count) = call(&node, "GET", "/.kibana_1/_count", None);
    assert_eq!(count["count"], 5, "{count}");

    let (status, got) = call(&node, "GET", "/.kibana/_doc/config:1", None);
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["_index"], ".kibana_1", "{got}");
    assert_eq!(got["_source"]["type"], "config", "{got}");
    let (status, source) = call(&node, "GET", "/.kibana/_source/config:2", None);
    assert_eq!(
        (status, &source["type"]),
        (200, &Value::from("config")),
        "{source}"
    );
    let mget = r#"{"docs":[{"_index":".kibana","_id":"config:1"},{"_index":".kibana","_id":"b:2"},{"_index":".kibana","_id":"none"}]}"#;
    let (status, docs) = call(&node, "POST", "/_mget", Some(mget));
    assert_eq!(status, 200, "{docs}");
    let found: Vec<_> = docs["docs"]
        .as_array()
        .expect("docs")
        .iter()
        .map(|d| (d["_index"].clone(), d["found"].clone()))
        .collect();
    assert_eq!(
        found,
        [
            (".kibana_1".into(), true.into()),
            (".kibana_1".into(), true.into()),
            (".kibana_1".into(), false.into())
        ],
        "{docs}"
    );
    let (status, docs) = call(
        &node,
        "POST",
        "/.kibana/_mget",
        Some(r#"{"ids":["config:2"]}"#),
    );
    assert_eq!(status, 200, "{docs}");
    assert_eq!(docs["docs"][0]["found"], true, "{docs}");
}

// AC-3, AC-7
#[test]
fn documents_are_updated_and_deleted_through_an_alias() {
    let dir = TempDir::new("boot-doc-alias-update");
    let node = boot(dir.path());
    made(&node, &[".kibana_1"], KIBANA);
    let (_, put) = call(
        &node,
        "PUT",
        "/.kibana/_doc/d?refresh=true",
        Some(r#"{"title":"a"}"#),
    );
    let (seq_no, term) = (put["_seq_no"].clone(), put["_primary_term"].clone());
    let target =
        format!("/.kibana/_update/d?if_seq_no={seq_no}&if_primary_term={term}&refresh=true");
    let (status, body) = call(&node, "POST", &target, Some(r#"{"doc":{"title":"b"}}"#));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["_index"], ".kibana_1", "{body}");
    let (status, body) = call(&node, "POST", &target, Some(r#"{"doc":{"title":"c"}}"#));
    assert_eq!(status, 409, "{body}");
    let (_, body) = call(
        &node,
        "POST",
        "/.kibana/_update/d",
        Some(r#"{"doc":{"title":"b"}}"#),
    );
    assert_eq!(
        (&body["result"], &body["_index"]),
        (&"noop".into(), &".kibana_1".into()),
        "{body}"
    );
    let bulk = "{\"update\":{\"_id\":\"d\"}}\n{\"doc\":{\"title\":\"e\"}}\n";
    let (status, body) = call(&node, "POST", "/.kibana/_bulk?refresh=true", Some(bulk));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["items"][0]["update"]["_index"], ".kibana_1", "{body}");
    let (_, got) = call(&node, "GET", "/.kibana_1/_doc/d", None);
    assert_eq!(got["_source"]["title"], "e", "{got}");
    let (status, body) = call(&node, "DELETE", "/.kibana/_doc/d?refresh=true", None);
    assert_eq!(
        (status, &body["result"]),
        (200, &"deleted".into()),
        "{body}"
    );
    let (status, _) = call(&node, "GET", "/.kibana_1/_doc/d", None);
    assert_eq!(status, 404);
}

// AC-4, AC-5
#[test]
fn an_alias_of_several_indexes_writes_to_its_write_index_and_refuses_a_get() {
    let dir = TempDir::new("boot-doc-alias-several");
    let node = boot(dir.path());
    made(
        &node,
        &["w1", "w2", "n1", "n2"],
        r#"{"actions":[{"add":{"index":"w1","alias":"w"}},{"add":{"index":"w2","alias":"w","is_write_index":true}},{"add":{"index":"n1","alias":"n"}},{"add":{"index":"n2","alias":"n"}}]}"#,
    );
    let (status, body) = call(&node, "PUT", "/w/_doc/1?refresh=true", Some("{}"));
    assert_eq!((status, &body["_index"]), (201, &"w2".into()), "{body}");
    let (status, body) = call(&node, "GET", "/w/_doc/1", None);
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["error"]["reason"],
        "alias [w] has more than one index associated with it [w1, w2], can't execute a single index op",
        "{body}"
    );
    let (status, body) = call(&node, "PUT", "/n/_doc/1", Some("{}"));
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("no write index is defined for alias [n].")),
        "{body}"
    );
    let bulk = "{\"index\":{\"_index\":\"n\",\"_id\":\"1\"}}\n{}\n{\"index\":{\"_index\":\"n\",\"_id\":\"2\"}}\n{}\n";
    let (_, body) = call(&node, "POST", "/_bulk", Some(bulk));
    for item in body["items"].as_array().expect("items") {
        assert_eq!(item["index"]["status"], 400, "{body}");
    }
    let (status, body) = call(&node, "PUT", "/w/_doc/2?require_alias=true", Some("{}"));
    assert_eq!((status, &body["_index"]), (201, &"w2".into()), "{body}");
    let (status, body) = call(&node, "PUT", "/w1/_doc/2?require_alias=true", Some("{}"));
    assert_eq!(status, 404, "{body}");
}

// AC-6
#[test]
fn a_data_stream_keeps_its_answer_and_a_moved_alias_is_seen_at_once() {
    let dir = TempDir::new("boot-doc-alias-moved");
    let node = boot(dir.path());
    made(
        &node,
        &["m1", "m2"],
        r#"{"actions":[{"add":{"index":"m1","alias":"m"}}]}"#,
    );
    assert_eq!(
        call(&node, "PUT", "/m/_doc/1", Some("{}")).1["_index"],
        "m1"
    );
    let swap =
        r#"{"actions":[{"remove":{"index":"m1","alias":"m"}},{"add":{"index":"m2","alias":"m"}}]}"#;
    assert_eq!(call(&node, "POST", "/_aliases", Some(swap)).0, 200);
    assert_eq!(
        call(&node, "PUT", "/m/_doc/1", Some("{}")).1["_index"],
        "m2"
    );
    let template = r#"{"index_patterns":["logs-*"],"data_stream":{}}"#;
    let (status, body) = call(&node, "PUT", "/_index_template/logs", Some(template));
    assert_eq!(status, 200, "{body}");
    let (status, body) = call(&node, "PUT", "/_data_stream/logs-a", None);
    assert_eq!(status, 200, "{body}");
    for (method, target, body) in [
        ("GET", "/logs-a/_doc/1", None),
        ("PUT", "/logs-a/_doc/1?op_type=create", Some("{}")),
    ] {
        let (status, answer) = call(&node, method, target, body);
        assert_eq!(status, 404, "{target}: {answer}");
    }
}

const BUCKET: &str = "docalias";
const REGION: &str = "us-east-1";

fn boot_s3(endpoint: &str) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => "a",
                "OSS_S3_SECRET_KEY" => "s",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The store requests `work` makes, of every kind.
fn gets(server: &S3Server, work: impl FnOnce()) -> u64 {
    let get = |s: &S3Server| {
        S3Op::ALL
            .iter()
            .map(|op| s.store().meter().count(*op))
            .sum::<u64>()
    };
    let before = get(server);
    work();
    get(server).saturating_sub(before)
}

// AC-8
#[test]
fn a_get_through_an_alias_costs_one_register_read_and_an_mget_reads_it_once() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new("a", "s"),
    )
    .expect("the S3 front end");
    let node = boot_s3(&server.endpoint());
    made(&node, &[".kibana_1"], KIBANA);
    let (status, body) = call(&node, "PUT", "/.kibana/_doc/1?refresh=true", Some("{}"));
    assert_eq!(status, 201, "{body}");
    let one = r#"{"docs":[{"_index":".kibana","_id":"1"}]}"#;
    let many = r#"{"docs":[{"_index":".kibana","_id":"1"},{"_index":".kibana","_id":"2"},{"_index":".kibana","_id":"3"},{"_index":".kibana","_id":"4"}]}"#;
    // Warm the index and the alias's paths first.
    for _ in 0..2 {
        assert_eq!(call(&node, "GET", "/.kibana/_doc/1", None).0, 200);
        assert_eq!(call(&node, "GET", "/.kibana_1/_doc/1", None).0, 200);
        assert_eq!(call(&node, "POST", "/_mget", Some(many)).0, 200);
    }
    let direct = gets(&server, || {
        assert_eq!(call(&node, "GET", "/.kibana_1/_doc/1", None).0, 200);
    });
    let aliased = gets(&server, || {
        assert_eq!(call(&node, "GET", "/.kibana/_doc/1", None).0, 200);
    });
    assert_eq!(
        aliased,
        direct.saturating_add(1),
        "direct {direct}, aliased {aliased}"
    );
    let once = gets(&server, || {
        assert_eq!(call(&node, "POST", "/_mget", Some(one)).0, 200);
    });
    let four = gets(&server, || {
        assert_eq!(call(&node, "POST", "/_mget", Some(many)).0, 200);
    });
    assert_eq!(four, once, "one item {once}, four items {four}");
}
