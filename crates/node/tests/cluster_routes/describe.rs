//! Stock cluster settings metadata selection over a real HTTP socket.

use super::*;
use oss_blob::S3Op;
use serde_json::{Value, json};

const ROUTE: &str = "/_cluster/settings/_describe";
const SIZE: &str = "serverless.sql.size_limit";

fn reply(r: &cluster_support::Rig, query: &str) -> (u16, Value) {
    let response = get(r, &format!("{ROUTE}{query}"));
    (
        response.status,
        serde_json::from_str(&response.text()).expect("describe JSON"),
    )
}

#[test]
fn cluster_setting_definitions_use_declared_metadata_without_store_reads() {
    let r = rig();
    let (status, exact) = reply(&r, &format!("?settings={SIZE}"));
    assert_eq!(status, 200);
    let info = &exact["settings"][SIZE];
    assert!(info["dynamic"].is_boolean(), "{info}");
    assert!(
        info["default"]
            .as_str()
            .is_some_and(|value| value.parse::<u64>().is_ok()),
        "{info}"
    );
    assert!(info["validation"]["type"].is_string(), "{info}");
    assert!(info["description"].is_string(), "{info}");

    let update = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.sql.size_limit":123}}"#),
    );
    assert_eq!(update.status, 200, "{}", update.text());

    let counts = || S3Op::ALL.map(|operation| r.store.meter().count(operation));
    let before = counts();
    assert_eq!(
        reply(&r, &format!("?settings={SIZE},{SIZE},unknown")),
        (200, exact.clone())
    );
    let (status, wildcard) = reply(&r, "?settings=serverless.sql.*,unknown");
    assert_eq!(status, 200);
    assert_eq!(wildcard["settings"][SIZE], *info);
    assert_eq!(
        reply(&r, "?settings=unknown"),
        (200, json!({"settings":{}}))
    );
    assert_eq!(
        reply(
            &r,
            &format!("?settings={SIZE}&filter_path=settings.*.dynamic")
        ),
        (
            200,
            json!({"settings": {(SIZE): {"dynamic": info["dynamic"]}}})
        ),
    );
    assert_eq!(counts(), before);
}

#[test]
fn cluster_setting_definition_selectors_have_stock_validation() {
    let r = rig();
    for (query, reason) in [
        (
            "",
            "settings must contain at least one setting name or prefix",
        ),
        (
            "?settings=,,",
            "settings must contain at least one setting name or prefix",
        ),
        (
            "?settings=serverless.sql.size_limit,,x",
            "settings must not contain blank names",
        ),
        (
            "?settings=abc.",
            "settings must contain exact setting names; got [abc.]",
        ),
        (
            "?settings=abc*",
            "settings may use a single trailing wildcard such as cluster.routing.allocation.*; got [abc*]",
        ),
    ] {
        let (status, body) = reply(&r, query);
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["error"]["type"], "action_request_validation_exception");
        assert_eq!(
            body["error"]["reason"],
            format!("Validation Failed: 1: {reason};")
        );
        assert_eq!(
            body["error"]["root_cause"][0]["reason"],
            body["error"]["reason"]
        );
    }
}

#[test]
fn cluster_description_reports_the_canonical_loaded_plugin_setting_keys() {
    use oss_ext::manifest::Manifest;
    use oss_node::plugin_gates::settings::PluginSettings;
    use std::sync::Arc;

    const DECLARATIONS: &str = r#"{"plugin":{"id":"setp","version":"1.0.0","api":"1.0"},
"points":[{"name":"lifecycle","version":1}],
"events":["settings.changed"],
"settings":[
{"key":"plugins.setp.valid","type":"bool","default":true,"dynamic":true,"doc":"valid"},
{"key":"plugins.setp.doubled..dot","type":"bool","default":false,"doc":"legacy declaration"},
{"key":"plugins.setp.trailing.","type":"bool","default":false,"doc":"legacy declaration"},
{"key":"plugins.setp.indexed.0","type":"bool","default":false,"doc":"legacy declaration"}]}"#;
    let manifest = Manifest::parse(DECLARATIONS.as_bytes()).expect("plugin manifest");
    let settings = Arc::new(PluginSettings::default());
    settings.declare([(manifest.id(), manifest.settings())]);
    for name in ["valid", "doubled..dot", "trailing.", "indexed.0"] {
        assert!(settings.get(&format!("plugins.setp.{name}")).is_some());
    }
    let r = cluster_support::rig_with_plugin_settings(settings);
    let describe = |selector| reply(&r, &format!("?settings={selector}"));
    let expected = json!({"settings": {"plugins.setp.valid": {
        "default": "true", "description": "valid", "dynamic": true,
        "validation": {"type": "boolean"}
    }}});
    for selector in ["plugins.setp.*", "plugins.setp.valid"] {
        assert_eq!(describe(selector), (200, expected.clone()));
    }
    assert_eq!(
        describe("plugins.setp.indexed.0"),
        (200, json!({"settings":{}}))
    );
    for selector in ["plugins.setp.doubled..dot", "plugins.setp.trailing."] {
        assert_eq!(describe(selector).0, 400);
    }
}
