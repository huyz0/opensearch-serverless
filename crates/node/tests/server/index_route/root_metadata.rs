use super::*;

use oss_format::{AliasRecord, IndexRecord};
use oss_mem::{BudgetConfig, Pool};
use serde_json::{Value, json};

fn catalogue() -> Rig {
    let config = BudgetConfig::new(256 << 20)
        .with_pool(Pool::RequestBodies, 64 << 20)
        .expect("fits");
    let r = rig_with(&MemoryBudget::new(&config), BUF);
    let mut buffer = [0u8; BUF];
    for (name, settings) in [
        ("root-meta-open", br#"{"index.hidden":"false"}"#.as_slice()),
        ("root-meta-hidden", br#"{"index.hidden":"true"}"#.as_slice()),
    ] {
        let mut record = IndexRecord::new(name, name, 1);
        let mapping = if name.ends_with("-hidden") {
            r#"{"properties":{"title":{"type":"text"},"location":{"type":"keyword"}}}"#
        } else {
            r#"{"_routing":{"required":true},"properties":{"title":{"type":"text","fields":{"keyword":{"type":"keyword"}}},"location":{"type":"geo_point"}}}"#
        };
        record.mapping = Some(mapping.into());
        record.settings = settings;
        record.created_at_millis = if name.ends_with("-hidden") {
            1_700_000_040_000
        } else {
            1_700_000_000_123
        };
        record.created_version_id = 137_317_827;
        r.descriptors
            .create(&record, 1, &mut buffer)
            .expect("descriptor");
    }
    r
}

fn json_at(r: &Rig, path: &str, status: u16) -> Value {
    let reply = call(r, "GET", path, None);
    assert_eq!(reply.status, status, "{path}: {}", reply.text());
    serde_json::from_str(&reply.text()).expect("JSON metadata")
}

#[test]
fn root_metadata_selects_concrete_open_and_hidden_mappings() {
    let r = catalogue();
    let g = r.store.meter().count(S3Op::Get);
    let l = r.store.meter().count(S3Op::List);
    let exact = json_at(&r, "/_mapping?index=root-meta-open", 200);
    assert_eq!(
        exact["root-meta-open"]["mappings"]["properties"]["title"]["type"],
        "text"
    );
    assert_eq!(r.store.meter().count(S3Op::Get).saturating_sub(g), 1);
    assert_eq!(r.store.meter().count(S3Op::List), l);
    let open = json_at(&r, "/_mappings?index=root-meta-*", 200);
    assert_eq!(open, exact);
    let all = json_at(&r, "/_mapping?index=root-meta-*&expand_wildcards=all", 200);
    assert!(all.get("root-meta-hidden").is_some());
    let removed = json_at(&r, "/_mapping?index=root-meta-*,-root-meta-open", 200);
    assert_eq!(removed, json!({}));
}

#[test]
fn root_metadata_resolves_alias_and_stream_members_without_listing() {
    let r = catalogue();
    let mut buffer = [0u8; BUF];
    r.descriptors
        .create_alias(
            &AliasRecord::new("metadata-alias", &["root-meta-open", "root-meta-hidden"]),
            1,
            &mut buffer,
        )
        .expect("alias");
    let mut stream = AliasRecord::new("metadata-stream", &["root-meta-open"]);
    stream.data_stream = true;
    stream.generation = 1;
    r.descriptors
        .create_alias(&stream, 1, &mut buffer)
        .expect("stream");
    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let got = json_at(&r, "/_mapping?index=metadata-stream,metadata-alias", 200);
    assert_eq!(got.as_object().expect("index mappings").len(), 2);
    assert!(got.get("root-meta-open").is_some());
    assert!(got.get("root-meta-hidden").is_some());
    assert_eq!(r.store.meter().count(S3Op::Get).saturating_sub(gets), 4);
    assert_eq!(r.store.meter().count(S3Op::List), lists);
}

#[test]
fn root_metadata_fields_preserve_full_names_and_empty_selection_status() {
    let r = catalogue();
    let fields = json_at(
        &r,
        "/_mapping/field/title.*?index=root-meta-open&fields=location",
        200,
    );
    assert_eq!(
        fields,
        json!({"root-meta-open":{"mappings":{"title.keyword":{
            "full_name":"title.keyword", "mapping":{"keyword":{"type":"keyword"}}
        }}}})
    );
    assert_eq!(
        json_at(&r, "/_mapping/field/missing?index=root-meta-open", 200),
        json!({"root-meta-open":{"mappings":{}}})
    );
    assert_eq!(
        json_at(
            &r,
            "/_mapping/field/missing?index=absent&ignore_unavailable=true",
            404
        ),
        json!({})
    );
    let point = json_at(
        &r,
        "/_mapping/field/location?index=root-meta-open&include_defaults=true",
        200,
    );
    assert_eq!(
        point["root-meta-open"]["mappings"]["location"]["mapping"]["location"]["doc_values"],
        true
    );
    assert!(
        point["root-meta-open"]["mappings"]["location"]["mapping"]["location"]
            .get("null_value")
            .is_some_and(Value::is_null)
    );
    assert_eq!(
        json_at(
            &r,
            "/_mapping/field/location?index=root-meta-*&include_defaults=true",
            200
        ),
        point
    );
    let routing = json_at(&r, "/_mapping/field/_rout*?index=root-meta-open", 200);
    assert_eq!(
        routing,
        json!({"root-meta-open":{"mappings":{"_routing":{
            "full_name":"_routing", "mapping":{"_routing":{"required":true}}
        }}}})
    );
}

#[test]
fn root_metadata_settings_project_names_and_validate_stock_options() {
    let r = catalogue();
    let flat = json_at(
        &r,
        "/_settings?index=root-meta-open&name=index.number_of_*,index.hidden&flat_settings=true",
        200,
    );
    assert_eq!(
        flat,
        json!({"root-meta-open":{"settings":{
            "index.number_of_replicas":"0", "index.number_of_shards":"1", "index.hidden":"false"
        }}})
    );
    let nested = json_at(
        &r,
        "/_settings/index.hidden?index=root-meta-hidden&name=index.uuid",
        200,
    );
    assert_eq!(
        nested,
        json!({"root-meta-hidden":{"settings":{"index":{"hidden":"true"}}}})
    );
    assert_eq!(
        json_at(&r, "/_settings/hidden?index=root-meta-hidden", 200),
        json!({})
    );
    assert_eq!(
        json_at(
            &r,
            "/_settings/index.nonexistent?index=root-meta-open&include_defaults=true",
            200
        ),
        json!({"root-meta-open":{"settings":{},"defaults":{}}})
    );
    assert_eq!(
        json_at(
            &r,
            "/_settings?index=root-meta-open&name=index.creation_date_string,index.version.created_string&flat_settings=true&human=false",
            200
        ),
        json!({"root-meta-open":{"settings":{"index.creation_date_string":"2023-11-14T22:13:20.123Z","index.version.created_string":"3.10.0"}}})
    );
    assert_eq!(
        json_at(
            &r,
            "/_settings/index.creation_date_string?index=root-meta-hidden&human=true",
            200,
        ),
        json!({"root-meta-hidden":{"settings":{"index":{"creation_date_string":"2023-11-14T22:14Z"}}}})
    );
    let before = ops(&r);
    for (path, reason) in [
        (
            "/_settings?index=root-meta-open&local=bad",
            "Failed to parse value [bad]",
        ),
        (
            "/_mapping?index=root-meta-open&include_defaults=true",
            "unrecognized parameter: [include_defaults]",
        ),
        (
            "/_mapping?expand_wildcards=bad&bogus=1",
            "No valid expand wildcard value [bad]",
        ),
        (
            "/_mapping?expand_wildcards=bad&ignore_unavailable=bad",
            "No valid expand wildcard value [bad]",
        ),
        (
            "/_mapping?cluster_manager_timeout=1s&master_timeout=1s",
            "Please only use one",
        ),
        (
            "/_mapping/field/title?cluster_manager_timeout=1s",
            "unrecognized parameter: [cluster_manager_timeout]",
        ),
    ] {
        let err = json_at(&r, path, 400);
        assert!(
            err["error"]["reason"]
                .as_str()
                .expect("reason")
                .contains(reason),
            "{path}: {err}"
        );
    }
    assert_eq!(ops(&r), before);
}

#[test]
fn root_metadata_routes_use_the_deployment_authorization_boundary() {
    use oss_node::security_authz::{Rule, rule_of};
    use oss_rest::Method;
    for path in [
        "/_mapping",
        "/_mappings",
        "/_mapping/field/{fields}",
        "/_settings",
        "/_settings/{name}",
    ] {
        assert_eq!(rule_of(false, Some(Method::Get), path), Rule::AllAccess);
    }
}

#[test]
fn root_metadata_checks_metadata_blocks_for_each_projection() {
    let r = catalogue();
    let mut record = IndexRecord::new("root-meta-blocked", "root-meta-blocked", 1);
    record.settings = br#"{"index.blocks.metadata":"true"}"#;
    record.mapping = Some(MAPPING.into());
    r.descriptors
        .create(&record, 1, &mut [0; BUF])
        .expect("blocked descriptor");
    for path in [
        "/_mapping?index=root-meta-blocked",
        "/_settings?index=root-meta-blocked",
    ] {
        let err = json_at(&r, path, 403);
        assert_eq!(err["error"]["type"], "cluster_block_exception");
    }
    assert_eq!(
        json_at(&r, "/_mapping/field/title?index=root-meta-blocked", 404),
        json!({})
    );
    let mixed = json_at(&r, "/_mapping/field/title?index=root-meta-*", 200);
    assert!(mixed.get("root-meta-open").is_some());
    assert!(mixed.get("root-meta-blocked").is_none());
    assert!(mixed.get("root-meta-hidden").is_none());
}

#[test]
fn root_metadata_discovery_admits_only_selected_projections() {
    const LARGE_RECORD: usize = 256 << 10;
    let config = BudgetConfig::new(128 << 20)
        .with_pool(Pool::RequestBodies, 16 << 20)
        .expect("fits");
    let r = rig_with(&MemoryBudget::new(&config), LARGE_RECORD);
    let mut buffer = vec![0; LARGE_RECORD];
    let mapping = format!("{{\"_meta\":{{\"padding\":\"{}\"}}}}", "x".repeat(200_000));
    for n in 0..32 {
        let name = format!("probe-a-{n}");
        let mut record = IndexRecord::new(&name, &name, 1);
        record.settings = br#"{"index.hidden":"true"}"#;
        record.mapping = Some(mapping.as_str().into());
        r.descriptors
            .create(&record, 1, &mut buffer)
            .expect("hidden descriptor");
    }
    let mut visible = IndexRecord::new("probe-z", "probe-z", 1);
    visible.mapping = Some(MAPPING.into());
    r.descriptors
        .create(&visible, 1, &mut buffer)
        .expect("visible descriptor");
    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let got = json_at(&r, "/_mapping?index=probe-*", 200);
    assert_eq!(got.as_object().expect("index mappings").len(), 1);
    assert!(got.get("probe-z").is_some());
    assert_eq!(r.store.meter().count(S3Op::Get).saturating_sub(gets), 34);
    assert_eq!(r.store.meter().count(S3Op::List).saturating_sub(lists), 1);
}

#[test]
fn root_metadata_rejects_an_aggregate_beyond_the_response_cap() {
    const LARGE_RECORD: usize = 256 << 10;
    let config = BudgetConfig::new(256 << 20)
        .with_pool(Pool::RequestBodies, 64 << 20)
        .expect("fits");
    let r = rig_with(&MemoryBudget::new(&config), LARGE_RECORD);
    let mut buffer = vec![0; LARGE_RECORD];
    let mapping = format!("{{\"_meta\":{{\"padding\":\"{}\"}}}}", "x".repeat(240_000));
    for n in 0..19 {
        let name = format!("large-{n}");
        let mut record = IndexRecord::new(&name, &name, 1);
        record.mapping = Some(mapping.as_str().into());
        r.descriptors
            .create(&record, 1, &mut buffer)
            .expect("descriptor");
    }
    let error = json_at(&r, "/_mapping?index=large-*", 429);
    assert_eq!(error["error"]["type"], "circuit_breaking_exception");
    assert!(
        error["error"]["reason"]
            .as_str()
            .expect("reason")
            .contains("index metadata response")
    );
}

#[test]
fn root_metadata_reserves_retained_discovery_identities() {
    const LARGE_RECORD: usize = 256 << 10;
    let config = BudgetConfig::new(128 << 20)
        .with_pool(Pool::RequestBodies, 16 << 20)
        .expect("fits");
    let r = rig_with(&MemoryBudget::new(&config), LARGE_RECORD);
    let mut buffer = vec![0; LARGE_RECORD];
    let uuid = "x".repeat(200_000);
    for n in 0..48 {
        let name = format!("identity-{n}");
        let mut record = IndexRecord::new(&name, &uuid, 1);
        record.settings = br#"{"index.hidden":"true"}"#;
        r.descriptors
            .create(&record, 1, &mut buffer)
            .expect("hidden descriptor");
    }
    let error = json_at(&r, "/_mapping?index=identity-*", 429);
    assert_eq!(error["error"]["type"], "circuit_breaking_exception");
}
