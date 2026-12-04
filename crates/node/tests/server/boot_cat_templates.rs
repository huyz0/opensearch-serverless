//! docs/specs/cat-templates: a booted node answers the legacy template
//! gets as stock does with none stored, and draws its index templates in
//! `_cat/templates`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

fn boot(root: &std::path::Path, templates: bool) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_INDEX_TEMPLATES" => {
                    if templates {
                        "true"
                    } else {
                        "false"
                    }
                }
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    (r.status, r.text())
}

// AC-1
#[test]
fn a_legacy_template_get_answers_none_stored() {
    let dir = TempDir::new("boot-legacy-template");
    let node = boot(dir.path(), false);
    for (method, target, status, body) in [
        ("GET", "/_template", 200, "{}"),
        ("GET", "/_template/kibana_index_template*", 404, "{}"),
        ("GET", "/_template/x?local=true", 404, "{}"),
        ("HEAD", "/_template/x", 404, ""),
        ("HEAD", "/_template", 200, ""),
    ] {
        assert_eq!(
            call(&node, method, target, None),
            (status, body.to_owned()),
            "{method} {target}"
        );
    }
}

// AC-2, AC-3
#[test]
fn cat_templates_draws_the_index_templates_and_none_when_templates_are_off() {
    let dir = TempDir::new("boot-cat-templates");
    let node = boot(dir.path(), true);
    let component = r#"{"template":{"settings":{"number_of_shards":1}}}"#;
    let (status, answer) = call(&node, "PUT", "/_component_template/ct", Some(component));
    assert_eq!(status, 200, "{answer}");
    for (name, body) in [
        (
            "logs",
            r#"{"index_patterns":["logs-*","app-*"],"priority":5,"version":3,"composed_of":["ct"]}"#,
        ),
        ("metrics", r#"{"index_patterns":["metrics-*"]}"#),
    ] {
        let (status, answer) = call(
            &node,
            "PUT",
            &format!("/_index_template/{name}"),
            Some(body),
        );
        assert_eq!(status, 200, "{answer}");
    }
    let (status, text) = call(&node, "GET", "/_cat/templates?v&s=name", None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        text,
        "name    index_patterns  order version composed_of\n\
         logs    [logs-*, app-*] 5     3       [ct]\n\
         metrics [metrics-*]     0             []\n",
    );
    let (status, json) = call(&node, "GET", "/_cat/templates/met*?format=json&h=n,t", None);
    assert_eq!(status, 200, "{json}");
    assert_eq!(json, r#"[{"n":"metrics","t":"[metrics-*]"}]"#);

    let off = TempDir::new("boot-cat-templates-off");
    let node = boot(off.path(), false);
    assert_eq!(
        call(&node, "GET", "/_cat/templates", None),
        (200, String::new())
    );
}
