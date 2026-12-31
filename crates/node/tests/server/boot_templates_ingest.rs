//! docs/specs/boot-templates-ingest AC-1: which template and pipeline routes
//! a booted node serves.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path, set: &[&str]) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                other if set.contains(&other) => "true",
                other if set.iter().any(|s| s.strip_prefix('!') == Some(other)) => "false",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn status(node: &Node, method: &str, target: &str, body: Option<&str>) -> u16 {
    support::request(node.addr(), method, target, body.map(str::as_bytes)).status
}

const TEMPLATE: &str = r#"{"index_patterns":["logs-*"],"template":{"mappings":{"properties":{"n":{"type":"integer"}}}}}"#;
const PIPELINE: &str = r#"{"processors":[{"set":{"field":"a","value":"b"}}]}"#;

#[test]
fn a_booted_node_serves_the_template_and_pipeline_routes_only_when_each_is_set() {
    let off = TempDir::new("boot-authoring-off");
    let node = boot(
        off.path(),
        &["!OSS_INDEX_TEMPLATES", "!OSS_INGEST_PIPELINES"],
    );
    let put_template = |n: &Node| status(n, "PUT", "/_index_template/t", Some(TEMPLATE));
    let put_pipeline = |n: &Node| status(n, "PUT", "/_ingest/pipeline/p", Some(PIPELINE));
    let (template_off, pipeline_off) = (put_template(&node), put_pipeline(&node));
    assert!(template_off >= 400, "templates off: {template_off}");
    assert!(pipeline_off >= 400, "pipelines off: {pipeline_off}");

    let templates = TempDir::new("boot-authoring-templates");
    let node = boot(
        templates.path(),
        &["OSS_INDEX_TEMPLATES", "!OSS_INGEST_PIPELINES"],
    );
    assert_eq!(put_template(&node), 200);
    assert_eq!(put_pipeline(&node), pipeline_off);

    let pipelines = TempDir::new("boot-authoring-pipelines");
    let node = boot(
        pipelines.path(),
        &["!OSS_INDEX_TEMPLATES", "OSS_INGEST_PIPELINES"],
    );
    assert_eq!(put_pipeline(&node), 200);
    assert_eq!(put_template(&node), template_off);
}

// docs/specs/templates-default-on AC-2
#[test]
fn a_booted_node_with_no_variable_serves_the_template_and_pipeline_routes() {
    let dir = TempDir::new("boot-authoring-default");
    let node = boot(dir.path(), &[]);
    assert_eq!(
        status(&node, "PUT", "/_index_template/t", Some(TEMPLATE)),
        200
    );
    assert_eq!(
        status(&node, "PUT", "/_ingest/pipeline/p", Some(PIPELINE)),
        200
    );
}

// docs/specs/index-default-pipelines AC-5 and AC-6
#[test]
fn a_booted_index_applies_its_default_and_final_pipelines_and_a_node_without_pipelines_refuses_them()
 {
    let dir = TempDir::new("boot-default-pipelines");
    let node = boot(dir.path(), &["OSS_INGEST_PIPELINES"]);
    let first = r#"{"processors":[{"set":{"field":"tag","value":"AbC"}}]}"#;
    let last = r#"{"processors":[{"lowercase":{"field":"tag"}}]}"#;
    assert_eq!(
        status(&node, "PUT", "/_ingest/pipeline/first", Some(first)),
        200
    );
    assert_eq!(
        status(&node, "PUT", "/_ingest/pipeline/last", Some(last)),
        200
    );
    let create =
        r#"{"settings":{"index.default_pipeline":"first","index":{"final_pipeline":"last"}}}"#;
    assert_eq!(status(&node, "PUT", "/docs", Some(create)), 200);
    let text = |target: &str| support::request(node.addr(), "GET", target, None).text();
    assert_eq!(
        status(&node, "PUT", "/docs/_doc/1", Some(r#"{"n":0}"#)),
        201
    );
    assert!(
        text("/docs/_doc/1").contains(r#""tag":"abc""#),
        "{}",
        text("/docs/_doc/1")
    );
    // `_none` skips the default; the final still runs over the source as sent.
    let bulk = "{\"index\":{\"_id\":\"2\",\"pipeline\":\"_none\"}}\n{\"tag\":\"XyZ\"}\n";
    assert_eq!(status(&node, "POST", "/docs/_bulk", Some(bulk)), 200);
    assert!(
        text("/docs/_doc/2").contains(r#""tag":"xyz""#),
        "{}",
        text("/docs/_doc/2")
    );
    let empty = r#"{"settings":{"index.default_pipeline":""}}"#;
    assert_eq!(status(&node, "PUT", "/blank", Some(empty)), 400);

    let off = TempDir::new("boot-default-pipelines-off");
    let node = boot(
        off.path(),
        &["!OSS_INDEX_TEMPLATES", "!OSS_INGEST_PIPELINES"],
    );
    assert_eq!(status(&node, "PUT", "/docs", Some(create)), 501);
}

// docs/specs/ebs-accept AC-1: `ebs` through a template stays 501 while
// the switch is off.
#[test]
fn an_ebs_storage_mode_named_by_a_template_is_refused_while_the_switch_is_off() {
    let dir = TempDir::new("boot-template-ebs");
    let node = boot(dir.path(), &["OSS_INDEX_TEMPLATES"]);
    let template = r#"{"index_patterns":["disk-*"],"template":{"settings":{"index.serverless.storage.mode":"ebs"}}}"#;
    let put = support::request(
        node.addr(),
        "PUT",
        "/_index_template/d",
        Some(template.as_bytes()),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    let create = support::request(node.addr(), "PUT", "/disk-1", None);
    assert_eq!(create.status, 501, "{}", create.text());
    assert!(
        create
            .text()
            .contains("index.serverless.storage.mode [ebs]"),
        "{}",
        create.text()
    );
    let got = support::request(node.addr(), "GET", "/disk-1", None);
    assert_eq!(got.status, 404, "nothing created: {}", got.text());
}
