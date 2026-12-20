//! docs/specs/index-create-settings: the settings a create carries.

use super::*;

fn settings_text(r: &Rig, name: &str) -> String {
    let mut buf = vec![0u8; BUF];
    let rec = r
        .descriptors
        .get(name, &mut buf)
        .expect("read")
        .expect("there");
    String::from_utf8_lossy(rec.settings).into_owned()
}

// docs/specs/index-create-settings AC-1 and AC-6
#[test]
fn a_create_stores_the_settings_the_node_reads() {
    let r = rig();
    let body = r#"{"settings":{"number_of_shards":4,"index":{"refresh_interval":"5s"},"routing_partition_size":2,"number_of_routing_shards":8,"index.serverless.cost.tier":"small"}}"#;
    let reply = call(&r, "PUT", "/s", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let text = settings_text(&r, "s");
    assert_eq!(
        text,
        r#"{"index.serverless.cost.tier":"small","index.number_of_routing_shards":8,"index.refresh_interval":"5s","index.routing_partition_size":2}"#
    );
    assert_eq!(
        oss_node::writer::publish_age_of(text.as_bytes()),
        oss_writer::publish::lazy::PublishAge::Millis(5_000)
    );
    assert_eq!(
        oss_node::writer::tenancy_of(text.as_bytes())
            .tier
            .as_deref(),
        Some("small")
    );
    let exposed = call(&r, "GET", "/s/_settings/number_of_routing_shards", None);
    assert_eq!(exposed.status, 200, "{}", exposed.text());
    let settings: serde_json::Value = serde_json::from_str(&exposed.text()).unwrap();
    assert_eq!(
        settings["s"]["settings"]["index"]["number_of_routing_shards"],
        "8"
    );
}

#[test]
fn a_new_three_shard_index_keeps_the_stock_routing_scale() {
    let r = rig();
    let created = call(
        &r,
        "PUT",
        "/three",
        Some(r#"{"settings":{"number_of_shards":3}}"#),
    );
    assert_eq!(created.status, 200, "{}", created.text());
    let text = settings_text(&r, "three");
    let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(settings["index.number_of_routing_shards"], 768);
    assert_eq!(settings["index.serverless.routing.shards"], 768);
    let exposed = call(&r, "GET", "/three/_settings?flat_settings=true", None);
    assert_eq!(exposed.status, 200, "{}", exposed.text());
    assert!(!exposed.text().contains("index.serverless.routing.shards"));
    assert!(!exposed.text().contains("index.number_of_routing_shards"));
}

// docs/specs/index-create-settings AC-2
#[test]
fn a_bad_refresh_interval_is_refused_at_create() {
    let r = rig();
    for (i, bad) in ["fast", "1", "-2", "1.5s"].iter().enumerate() {
        let body = format!(r#"{{"settings":{{"refresh_interval":"{bad}"}}}}"#);
        let reply = call(&r, "PUT", &format!("/r{i}"), Some(&body));
        assert_eq!(reply.status, 400, "{bad}: {}", reply.text());
        assert!(
            reply.text().contains("refresh_interval"),
            "{}",
            reply.text()
        );
        assert!(record(&r, &format!("r{i}")).is_none());
    }
    for (i, good) in ["0", "-1", "500ms"].iter().enumerate() {
        let body = format!(r#"{{"settings":{{"refresh_interval":"{good}"}}}}"#);
        assert_eq!(
            call(&r, "PUT", &format!("/g{i}"), Some(&body)).status,
            200,
            "{good}"
        );
    }
}

// docs/specs/index-create-settings AC-3
#[test]
fn routing_settings_are_checked_against_the_shard_count() {
    let r = rig();
    for (i, (shards, key, value, ok)) in [
        (1, "routing_partition_size", 1, true),
        (1, "routing_partition_size", 2, false),
        (4, "routing_partition_size", 3, true),
        (4, "routing_partition_size", 4, false),
        (4, "routing_partition_size", 0, false),
        (4, "number_of_routing_shards", 8, true),
        (4, "number_of_routing_shards", 6, false),
        (4, "number_of_routing_shards", 2, false),
    ]
    .into_iter()
    .enumerate()
    {
        let body = format!(r#"{{"settings":{{"number_of_shards":{shards},"{key}":{value}}}}}"#);
        let reply = call(&r, "PUT", &format!("/x{i}"), Some(&body));
        assert_eq!(
            reply.status,
            if ok { 200 } else { 400 },
            "{body}: {}",
            reply.text()
        );
        assert_eq!(record(&r, &format!("x{i}")).is_some(), ok, "{body}");
    }
}

// docs/specs/index-create-settings AC-4
#[test]
fn other_settings_are_refused_and_named() {
    let r = rig();
    let body =
        r#"{"settings":{"blocks.write":"true","refresh_interval":"1s","index.analysis.a":"y"}}"#;
    let reply = call(&r, "PUT", "/o", Some(body));
    assert_eq!(reply.status, 501, "{}", reply.text());
    assert!(
        reply
            .text()
            .contains("[index.analysis.a, index.blocks.write]"),
        "{}",
        reply.text()
    );
    assert!(record(&r, "o").is_none());
}

// docs/specs/index-create-settings AC-5
#[test]
fn a_templates_settings_apply_and_the_request_wins() {
    let r = templated_rig(&[(
        DocKind::IndexTemplate,
        "logs",
        r#"{"index_patterns":["logs-*"],"template":{"settings":{"index":{"refresh_interval":"5s","routing_partition_size":1}}}}"#,
    )]);
    assert_eq!(call(&r, "PUT", "/logs-1", None).status, 200);
    assert_eq!(
        settings_text(&r, "logs-1"),
        r#"{"index.refresh_interval":"5s","index.routing_partition_size":1}"#
    );
    let own = r#"{"settings":{"refresh_interval":"1s"}}"#;
    assert_eq!(call(&r, "PUT", "/logs-2", Some(own)).status, 200);
    assert_eq!(
        settings_text(&r, "logs-2"),
        r#"{"index.refresh_interval":"1s","index.routing_partition_size":1}"#
    );
}

// docs/specs/index-create-settings AC-4
#[test]
fn a_template_setting_the_node_does_not_read_is_refused_not_dropped() {
    let r = templated_rig(&[(
        DocKind::IndexTemplate,
        "logs",
        r#"{"index_patterns":["logs-*"],"template":{"settings":{"index":{"analysis":{"a":"x"}}}}}"#,
    )]);
    let reply = call(&r, "PUT", "/logs-1", None);
    assert_eq!(reply.status, 501);
    assert!(record(&r, "logs-1").is_none());
}

// docs/specs/core-index-settings AC-1 and AC-2
#[test]
fn core_settings_the_node_only_stores_are_accepted_and_kept() {
    let r = rig();
    let body = r#"{"settings":{"index":{"codec":"best_compression","priority":5,"translog":{"durability":"async"},"routing.allocation.require.box":"hot","search.slowlog.threshold.query.warn":"10s"},"refresh_interval":"2s"}}"#;
    let reply = call(&r, "PUT", "/c", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        settings_text(&r, "c"),
        r#"{"index.codec":"best_compression","index.priority":5,"index.refresh_interval":"2s","index.routing.allocation.require.box":"hot","index.search.slowlog.threshold.query.warn":"10s","index.translog.durability":"async"}"#
    );
}

// docs/specs/core-index-settings AC-3
#[test]
fn a_bad_core_value_is_refused_and_writes_nothing() {
    let r = rig();
    for (i, body) in [
        r#"{"settings":{"index.codec":"gzip"}}"#,
        r#"{"settings":{"index.priority":"high"}}"#,
        r#"{"settings":{"index.queries.cache.enabled":"yes"}}"#,
    ]
    .iter()
    .enumerate()
    {
        let name = format!("b{i}");
        let reply = call(&r, "PUT", &format!("/{name}"), Some(body));
        assert_eq!(reply.status, 400, "{body}: {}", reply.text());
        assert!(record(&r, &name).is_none());
    }
}

// docs/specs/core-index-settings AC-4
#[test]
fn a_core_setting_that_would_change_behaviour_is_still_refused() {
    let r = rig();
    let body = r#"{"settings":{"index.blocks.write":true,"index.codec":"lz4"}}"#;
    let reply = call(&r, "PUT", "/x", Some(body));
    assert_eq!(reply.status, 501, "{}", reply.text());
    assert!(
        reply.text().contains("[index.blocks.write]"),
        "{}",
        reply.text()
    );
    assert!(record(&r, "x").is_none());
}

// docs/specs/index-max-result-window AC-7, AC-8
#[test]
fn max_result_window_is_checked_and_stored_at_create() {
    let r = rig();
    for (i, (value, ok)) in [
        ("50", true),
        ("10000", true),
        ("10001", false),
        ("0", false),
        ("-1", false),
        ("\"50.5\"", false),
        ("\"x\"", false),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("w{i}");
        let body = format!(r#"{{"settings":{{"index":{{"max_result_window":{value}}}}}}}"#);
        let reply = call(&r, "PUT", &format!("/{name}"), Some(&body));
        assert_eq!(
            reply.status,
            if ok { 200 } else { 400 },
            "{body}: {}",
            reply.text()
        );
        assert_eq!(record(&r, &name).is_some(), ok, "{body}");
        if !ok {
            assert!(
                reply.text().contains("illegal_argument_exception"),
                "{body}: {}",
                reply.text()
            );
        }
    }
    assert!(
        settings_text(&r, "w1").contains(r#""index.max_result_window":10000"#),
        "{}",
        settings_text(&r, "w1")
    );
    assert!(
        settings_text(&r, "w0").contains(r#""index.max_result_window":50"#),
        "{}",
        settings_text(&r, "w0")
    );
}

// docs/specs/core-index-settings AC-5
#[test]
fn auto_expand_replicas_is_checked_and_stored_as_dashboards_sets_it() {
    let r = rig();
    // Dashboards' saved-objects index, as its migration creates it.
    let body = r#"{"mappings":{"dynamic":"strict","properties":{"type":{"type":"keyword"},"updated_at":{"type":"date"}}},"settings":{"number_of_shards":1,"auto_expand_replicas":"0-1"}}"#;
    let reply = call(&r, "PUT", "/.osd_1", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        settings_text(&r, ".osd_1").contains(r#""index.auto_expand_replicas":"0-1""#),
        "{}",
        settings_text(&r, ".osd_1")
    );
    for (i, value) in ["0-all", "false"].iter().enumerate() {
        let body = format!(r#"{{"settings":{{"index.auto_expand_replicas":"{value}"}}}}"#);
        let reply = call(&r, "PUT", &format!("/ae{i}"), Some(&body));
        assert_eq!(reply.status, 200, "{value}: {}", reply.text());
    }
    let reply = call(
        &r,
        "PUT",
        "/ae-bad",
        Some(r#"{"settings":{"index.auto_expand_replicas":"two"}}"#),
    );
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply
            .text()
            .contains("failed to parse [index.auto_expand_replicas] from value: [two] at index -1"),
        "{}",
        reply.text()
    );
    assert!(record(&r, "ae-bad").is_none());
}

// docs/specs/ebs-opt-in AC-1 and AC-2
#[test]
fn the_storage_mode_is_stored_as_hybrid_and_ebs_is_refused_until_built() {
    let r = rig();
    let body = r#"{"settings":{"index":{"serverless":{"storage":{"mode":"hybrid"},"copies":{"publish_gate":"enforce"}}}}}"#;
    let reply = call(&r, "PUT", "/h", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        settings_text(&r, "h"),
        r#"{"index.serverless.copies.publish_gate":"enforce","index.serverless.storage.mode":"hybrid"}"#
    );
    let ebs = call(
        &r,
        "PUT",
        "/e",
        Some(r#"{"settings":{"index.serverless.storage.mode":"ebs"}}"#),
    );
    assert_eq!(ebs.status, 501, "{}", ebs.text());
    assert!(ebs.text().contains("quorum write log"), "{}", ebs.text());
    let mut buf = vec![0u8; BUF];
    assert!(r.descriptors.get("e", &mut buf).expect("read").is_none());
    let unknown = call(
        &r,
        "PUT",
        "/u",
        Some(r#"{"settings":{"index.serverless.storage.mode":"tape"}}"#),
    );
    assert_eq!(unknown.status, 400, "{}", unknown.text());
}

// docs/specs/index-mapping-limits AC-3, AC-4
#[test]
fn mapping_limits_are_checked_stored_and_applied_to_the_create_mapping() {
    let r = rig();
    for (i, (key, value, ok)) in [
        ("total_fields", "2000", true),
        ("total_fields", "0", true),
        ("total_fields", "50000", true),
        ("total_fields", "50001", false),
        ("total_fields", "-1", false),
        ("total_fields", "\"x\"", false),
        ("depth", "1", true),
        ("depth", "0", false),
        ("depth", "30", true),
        ("depth", "31", false),
        ("nested_fields", "0", true),
        ("nested_fields", "10000", true),
        ("nested_fields", "10001", false),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("l{i}");
        let body = format!(r#"{{"settings":{{"index.mapping.{key}.limit":{value}}}}}"#);
        let reply = call(&r, "PUT", &format!("/{name}"), Some(&body));
        assert_eq!(
            reply.status,
            if ok { 200 } else { 400 },
            "{body}: {}",
            reply.text()
        );
        assert_eq!(record(&r, &name).is_some(), ok, "{body}");
    }
    assert!(
        settings_text(&r, "l0").contains(r#""index.mapping.total_fields.limit":2000"#),
        "{}",
        settings_text(&r, "l0")
    );
    let fields: Vec<String> = (0..1100)
        .map(|i| format!(r#""f{i}":{{"type":"keyword"}}"#))
        .collect();
    let wide = format!(r#""mappings":{{"properties":{{{}}}}}"#, fields.join(","));
    let refused = call(&r, "PUT", "/wide_default", Some(&format!("{{{wide}}}")));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("Limit of total fields [1000] has been exceeded"),
        "{}",
        refused.text()
    );
    let raised = format!(r#"{{{wide},"settings":{{"index.mapping.total_fields.limit":1200}}}}"#);
    let ok = call(&r, "PUT", "/wide_raised", Some(&raised));
    assert_eq!(ok.status, 200, "{}", ok.text());
    let tight = format!(r#"{{{wide},"settings":{{"index.mapping.total_fields.limit":1099}}}}"#);
    let refused = call(&r, "PUT", "/wide_tight", Some(&tight));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("Limit of total fields [1099] has been exceeded"),
        "{}",
        refused.text()
    );
}
