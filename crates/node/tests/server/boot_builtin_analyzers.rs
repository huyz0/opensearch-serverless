//! docs/specs/builtin-analyzers: a booted node indexes and searches a text field with the
//! `keyword`, `whitespace`, `simple`, `stop` and `english` analyzers.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

#[test]
fn preview_builtins_keep_index_analyzer_precedence() {
    let dir = TempDir::new("preview-override");
    let node = boot(dir.path());
    let settings = r#"{"settings":{"analysis":{"analyzer":{"classic":{"type":"custom","tokenizer":"keyword"}}}}}"#;
    let made = call(&node, "PUT", "/a", Some(settings));
    assert_eq!(made.status, 200, "{}", made.text());
    let query = r#"{"analyzer":"classic","text":"The Fox"}"#;
    let reply = call(&node, "POST", "/a/_analyze", Some(query));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        reply.text().contains(r#""token":"The Fox""#),
        "{}",
        reply.text()
    );
}

#[test]
fn preview_builtins_resolve_mapped_fields() {
    let dir = TempDir::new("preview-fields");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"properties":{"w":{"type":"text","analyzer":"whitespace"},"s":{"type":"text","analyzer":"simple"},"t":{"type":"text","analyzer":"stop"}}}}"#;
    assert_eq!(call(&node, "PUT", "/a", Some(mapping)).status, 200);
    for (field, name) in [("w", "whitespace"), ("s", "simple"), ("t", "stop")] {
        let text = "The Foo-42";
        let by_field = format!(r#"{{"field":"{field}","text":"{text}"}}"#);
        let by_name = format!(r#"{{"analyzer":"{name}","text":"{text}"}}"#);
        let reply = call(&node, "POST", "/a/_analyze", Some(&by_field));
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(
            reply.text(),
            call(&node, "GET", "/_analyze", Some(&by_name)).text()
        );
    }
}

// AC-1, AC-2, AC-3, AC-4
#[test]
fn builtin_analyzers_index_and_match_with_the_same_terms() {
    let dir = TempDir::new("boot-builtin-analyzers");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"properties":{"k":{"type":"text","analyzer":"keyword"},"w":{"type":"text","analyzer":"whitespace"},"s":{"type":"text","analyzer":"simple"},"t":{"type":"text","analyzer":"stop"},"e":{"type":"text","analyzer":"english"},"std":{"type":"text"}}}}"#;
    let made = call(&node, "PUT", "/a", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc = r#"{"k":"Foo Bar-1","w":"Foo Bar-1 baz","s":"Foo Bar-1 b2c","t":"The Quick and the dead","e":"Running dogs of John's ponies","std":"Foo Bar-1"}"#;
    let r = call(&node, "PUT", "/a/_doc/1?refresh=true", Some(doc));
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let total = |q: &str| -> String {
        let r = call(
            &node,
            "POST",
            "/a/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text()
    };
    let hits = |q: &str| total(q).contains(r#""value":1"#);
    // keyword: the whole text is one term, so only the whole text matches.
    assert!(hits(r#"{"match":{"k":"Foo Bar-1"}}"#));
    assert!(!hits(r#"{"match":{"k":"foo"}}"#));
    assert!(hits(r#"{"term":{"k":"Foo Bar-1"}}"#));
    // whitespace: case is kept, punctuation stays in the term.
    assert!(hits(r#"{"match":{"w":"Bar-1"}}"#));
    assert!(!hits(r#"{"match":{"w":"bar"}}"#));
    assert!(hits(r#"{"match_phrase":{"w":"Bar-1 baz"}}"#));
    // simple: letters only, lowercased, digits dropped.
    assert!(hits(r#"{"match":{"s":"BAR"}}"#));
    assert!(hits(r#"{"match":{"s":"c"}}"#));
    assert!(!hits(r#"{"match":{"s":"1"}}"#));
    // stop: lowercased, English stop words removed.
    assert!(hits(r#"{"match":{"t":"QUICK"}}"#));
    assert!(
        !hits(r#"{"match":{"t":"the"}}"#)
            || total(r#"{"match":{"t":"the"}}"#).contains(r#""value":0"#)
    );
    // english: possessives dropped, stop words removed, Porter stems.
    assert!(hits(r#"{"match":{"e":"runs"}}"#));
    assert!(hits(r#"{"match":{"e":"dog"}}"#));
    assert!(hits(r#"{"match":{"e":"john"}}"#));
    assert!(hits(r#"{"match":{"e":"pony"}}"#));
    assert!(!hits(r#"{"match":{"e":"of"}}"#));
    assert!(hits(r#"{"match_phrase":{"e":"runs dog"}}"#));
    assert!(!hits(r#"{"match_phrase":{"e":"dog john"}}"#));
    assert!(hits(
        r#"{"query_string":{"query":"pony","default_field":"e"}}"#
    ));
    // A query_string term goes through the field's analyzer too.
    assert!(hits(
        r#"{"query_string":{"query":"Bar-1","default_field":"w"}}"#
    ));
    assert!(!hits(
        r#"{"query_string":{"query":"foo","default_field":"w"}}"#
    ));
    // standard stays what it was.
    assert!(hits(r#"{"match":{"std":"foo"}}"#));
    // Parts that would analyse with another analyzer refuse the field.
    for q in [
        r#"{"prefix":{"s":"fo"}}"#,
        r#"{"query_string":{"query":"fo*","default_field":"w"}}"#,
        r#"{"wildcard":{"w":"B*"}}"#,
    ] {
        let r = call(
            &node,
            "POST",
            "/a/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 400, "{q}: {}", r.text());
    }
    // A search analyzer may differ from a built-in analyzer.
    let ok = call(
        &node,
        "PUT",
        "/b",
        Some(
            r#"{"mappings":{"properties":{"w":{"type":"text","analyzer":"whitespace","search_analyzer":"standard"}}}}"#,
        ),
    );
    assert_eq!(ok.status, 200, "{}", ok.text());
}
