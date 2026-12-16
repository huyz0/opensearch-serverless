//! docs/specs/cluster-settings-defaults: `include_defaults` on the settings read.

use super::cluster_support::{call, get, rig};

#[test]
fn include_defaults_lists_the_declared_settings_the_register_does_not_hold() {
    let r = rig();
    let put = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.bucket":"auto","serverless.tail_overlay":"true"}}"#),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    // `include_defaults` lists every declared node setting the register does not hold, with its default.
    let flat = get(
        &r,
        "/_cluster/settings?flat_settings=true&include_defaults=true",
    );
    let json: serde_json::Value = serde_json::from_str(&flat.text()).expect("json");
    assert_eq!(
        json["persistent"],
        serde_json::json!({"serverless.bucket":"auto","serverless.tail_overlay":"true"})
    );
    let defaults = json["defaults"].as_object().expect("defaults");
    assert_eq!(defaults["serverless.activation.max_shards"], "0");
    assert_eq!(defaults["serverless.activation.hand_off.enabled"], "false");
    assert_eq!(defaults["serverless.activation.pinned_indexes"], "");
    assert!(
        !defaults.contains_key("serverless.bucket")
            && !defaults.contains_key("serverless.tail_overlay"),
        "a key the register holds is not a default"
    );
    assert!(defaults.len() > 50, "{}", defaults.len());
    // Nested, the same defaults sit under their dotted path.
    let nested = get(&r, "/_cluster/settings?include_defaults=true");
    let json: serde_json::Value = serde_json::from_str(&nested.text()).expect("json");
    assert_eq!(
        json["defaults"]["serverless"]["activation"]["max_shards"],
        "0"
    );
    // A declared setting the register holds moves from `defaults` to `persistent`.
    let set = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.activation.max_shards":"5"}}"#),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    let held = get(
        &r,
        "/_cluster/settings?flat_settings=true&include_defaults=true",
    );
    let json: serde_json::Value = serde_json::from_str(&held.text()).expect("json");
    assert_eq!(json["persistent"]["serverless.activation.max_shards"], "5");
    assert!(
        !json["defaults"]
            .as_object()
            .expect("defaults")
            .contains_key("serverless.activation.max_shards")
    );
    // Without it there is no `defaults` block.
    assert!(
        !get(&r, "/_cluster/settings?flat_settings=true")
            .text()
            .contains("defaults")
    );
}
