use super::*;

#[test]
fn root_named_and_wildcard_inventory_follow_stock_selection() {
    let r = rig();
    seeded(&r, "logs-a", 1);
    seeded(&r, "logs-b", 1);
    let streams = |path| {
        let reply = call(&r, "GET", path, None);
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        json(&reply)["data_streams"].clone()
    };
    let all = streams("/_data_stream/logs-*");
    assert_eq!(all.as_array().expect("array").len(), 2);
    assert_eq!(all[0]["name"], "logs-a");
    assert_eq!(all[1]["name"], "logs-b");
    assert_eq!(all[0]["timestamp_field"]["name"], "@timestamp");
    assert_eq!(all[0]["generation"], 1);
    assert_eq!(all[0]["status"], "GREEN");
    assert_eq!(all[0]["template"], "logs");
    assert_eq!(all[0]["indices"][0]["index_uuid"], "uuid-1");
    assert_eq!(all, streams("/_data_stream"));
    assert_eq!(all, streams("/_data_stream/_all"));
    let filtered = call(
        &r,
        "GET",
        "/_data_stream?filter_path=data_streams.name",
        None,
    );
    assert_eq!(filtered.status, 200);
    assert_eq!(
        json(&filtered),
        serde_json::json!({
            "data_streams": [{"name":"logs-a"}, {"name":"logs-b"}]
        })
    );

    assert_eq!(all, streams("/_data_stream?name="));
    assert_eq!(all, streams("/_data_stream/logs-b,logs-a"));
    assert_eq!(
        streams("/_data_stream/logs-a,logs-a"),
        serde_json::json!([all[0], all[0]])
    );
    assert_eq!(
        streams("/_data_stream/logs-*,%2Dlogs-a"),
        serde_json::json!([all[1]])
    );
    assert_eq!(
        streams("/_data_stream/logs-a?name=logs-b"),
        serde_json::json!([all[0]])
    );
    assert_eq!(
        streams("/_data_stream?name=logs-b"),
        serde_json::json!([all[1]])
    );
    assert_eq!(
        streams("/_data_stream/nonexistent-*"),
        serde_json::json!([])
    );
    assert_eq!(
        streams("/_data_stream/.ds-logs-a-000001"),
        serde_json::json!([])
    );
}

#[test]
fn inventory_reports_validation_and_missing_literals_as_stock_does() {
    let r = rig();
    seeded(&r, "logs-a", 1);
    let missing = call(&r, "GET", "/_data_stream/logs-*,missing", None);
    assert_eq!(missing.status, 404);
    let body = json(&missing);
    assert_eq!(body["error"]["type"], "index_not_found_exception");
    assert_eq!(body["error"]["resource.id"], "missing");
    assert_eq!(body["error"]["resource.type"], "index_or_alias");
    assert_eq!(body["error"]["index_uuid"], "_na_");
    let empty = call(&r, "GET", "/_data_stream?name=,,logs-a", None);
    assert_eq!(empty.status, 404);
    assert_eq!(json(&empty)["error"]["index"], "");
    let invalid = call(&r, "GET", "/_data_stream/logs-a,_all", None);
    assert_eq!(invalid.status, 400);
    assert_eq!(
        json(&invalid)["error"]["type"],
        "invalid_index_name_exception"
    );
    let option = call(&r, "GET", "/_data_stream?verbose=true", None);
    assert_eq!(option.status, 400);
    assert!(option.text().contains("unrecognized parameter: [verbose]"));
}

#[test]
fn the_inventory_uses_one_raw_list_and_one_warm_template_marker() {
    let r = rig();
    seeded(&r, "logs-a", 1);
    seeded(&r, "logs-b", 1);
    assert_eq!(call(&r, "GET", "/_data_stream/logs-*", None).status, 200);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    for (path, list) in [
        ("/_data_stream/logs-*", 1),
        ("/_data_stream/logs-a,logs-b", 0),
    ] {
        let start = counts();
        assert_eq!(call(&r, "GET", path, None).status, 200);
        for ((op, before), after) in S3Op::ALL.into_iter().zip(start).zip(counts()) {
            let expected = match op {
                S3Op::Get => 5,
                S3Op::List => list,
                _ => 0,
            };
            assert_eq!(after - before, expected, "{path} {op:?}");
        }
    }
    // ALLOC: one register buffer for the oversized catalog fixture.
    let mut scratch = vec![0; BUF];
    let descriptors = r.descriptors();
    for id in 0..257 {
        let name = format!("cap-{id}");
        descriptors
            .create(&IndexRecord::new(&name, &name, 1), 1, &mut scratch)
            .expect("index");
    }
    let start = counts();
    assert_eq!(call(&r, "GET", "/_data_stream/cap-*", None).status, 429);
    for ((op, before), after) in S3Op::ALL.into_iter().zip(start).zip(counts()) {
        assert_eq!(after - before, u64::from(op == S3Op::List), "{op:?}");
    }
    for (path, status, kind, gets) in [
        (
            "/_data_stream/_all,cap-*",
            400,
            "invalid_index_name_exception",
            0,
        ),
        (
            "/_data_stream/cap-*,_all",
            400,
            "invalid_index_name_exception",
            0,
        ),
        (
            "/_data_stream/missing,_all,cap-*",
            404,
            "index_not_found_exception",
            1,
        ),
        (
            "/_data_stream/*,-_all,cap-*",
            404,
            "index_not_found_exception",
            0,
        ),
        (
            "/_data_stream/logs-a,logs-a,logs-a,_all,cap-*",
            400,
            "invalid_index_name_exception",
            1,
        ),
        (
            "/_data_stream/logs-a,cap-*,_all",
            400,
            "invalid_index_name_exception",
            1,
        ),
    ] {
        let start = counts();
        let reply = call(&r, "GET", path, None);
        assert_eq!(reply.status, status, "{path}: {}", reply.text());
        assert_eq!(json(&reply)["error"]["type"], kind);
        for ((op, before), after) in S3Op::ALL.into_iter().zip(start).zip(counts()) {
            assert_eq!(
                after - before,
                if op == S3Op::Get { gets } else { 0 },
                "{path} {op:?}"
            );
        }
    }
}

#[test]
fn the_backing_index_cap_is_checked_before_backing_reads() {
    use oss_format::AliasRecord;

    let r = rig();
    // ALLOC: a bounded fixture with one more than the wide backing cap.
    let names: Vec<_> = (0..1025).map(|i| format!(".ds-logs-cap-{i:06}")).collect();
    // ALLOC: a borrowed reference per fixture name.
    let borrowed: Vec<_> = names.iter().map(String::as_str).collect();
    let mut alias = AliasRecord::new("logs-cap", &borrowed);
    alias.data_stream = true;
    alias.generation = 1025;
    // ALLOC: one descriptor register buffer for the fixture.
    r.descriptors()
        .create_alias(&alias, 1, &mut vec![0; BUF])
        .expect("seed stream");
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    let reply = call(&r, "GET", "/_data_stream/logs-*", None);
    assert_eq!(reply.status, 429, "{}", reply.text());
    for ((op, before), after) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
        let expected = u64::from(matches!(op, S3Op::List | S3Op::Get));
        assert_eq!(after - before, expected, "{op:?}");
    }
}

#[test]
fn the_minimum_node_budget_serves_a_named_stream_with_a_large_unrelated_template() {
    use oss_format::{MAX_DOC_BYTES, MAX_POINT_IN_TIME_BYTES};
    use oss_mem::{BudgetConfig, Pool};

    let limits = BudgetConfig::new(512 << 20)
        .with_pool(Pool::RequestBodies, 102 << 20)
        .expect("request pool fits the minimum node memory");
    let r = rig_with_stream_budget(MAX_POINT_IN_TIME_BYTES, MemoryBudget::new(&limits));
    seeded(&r, "logs-a", 1);
    let templates = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::IndexTemplate,
    )
    .expect("templates");
    // ALLOC: one near-limit fixture template that does not match the stream.
    let data = "x".repeat(MAX_DOC_BYTES.saturating_sub(128));
    let body = format!(r#"{{"index_patterns":["unrelated-*"],"_meta":{{"data":"{data}"}}}}"#);
    // ALLOC: bounded register scratch for this fixture.
    templates
        .put("big", body.as_bytes(), false, &mut vec![0; BUF])
        .expect("seed template");
    for _ in 0..2 {
        let reply = call(&r, "GET", "/_data_stream/logs-a", None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(json(&reply)["data_streams"][0]["template"], "logs");
    }
}

#[test]
fn independent_inventory_reads_share_a_round() {
    use std::time::Duration;

    let r = rig();
    seeded(&r, "logs-a", 1);
    seeded(&r, "logs-b", 1);
    assert_eq!(call(&r, "GET", "/_data_stream/logs-a", None).status, 200);
    r.rounds.reset(Duration::from_millis(125));
    let reply = call(&r, "GET", "/_data_stream/logs-*", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(r.rounds.calls().len(), 6, "{}", r.rounds.detail());
    assert_eq!(r.rounds.depth(), 4, "{}", r.rounds.detail());
}

#[test]
fn invalid_inventory_reads_distinct_literal_prefix_keys_in_one_round() {
    use std::time::Duration;

    let r = rig();
    seeded(&r, "logs-a", 1);
    seeded(&r, "logs-b", 1);
    r.rounds.reset(Duration::from_millis(125));
    let reply = call(&r, "GET", "/_data_stream/logs-a,logs-b,logs-a,_all", None);
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert_eq!(
        json(&reply)["error"]["type"],
        "invalid_index_name_exception"
    );
    assert_eq!(r.rounds.calls().len(), 2, "{}", r.rounds.detail());
    assert_eq!(r.rounds.depth(), 1, "{}", r.rounds.detail());
}

#[test]
fn named_inventory_admits_large_backing_bookkeeping_before_backing_requests() {
    use oss_format::{AliasRecord, MAX_POINT_IN_TIME_BYTES};
    use oss_mem::{BudgetConfig, Pool};
    use std::time::Duration;

    let limits = BudgetConfig::new(512 << 20)
        .with_pool(Pool::RequestBodies, 102 << 20)
        .expect("request pool");
    let budget = MemoryBudget::new(&limits);
    let r = rig_with_stream_budget(MAX_POINT_IN_TIME_BYTES, budget.clone());
    // ALLOC: a fixture with a large single stream still within its register size.
    let names: Vec<_> = (0..100_000).map(|id| format!("i{id:06}")).collect();
    // ALLOC: one reference per seed name.
    let refs: Vec<_> = names.iter().map(String::as_str).collect();
    let mut alias = AliasRecord::new("logs-large", &refs);
    alias.data_stream = true;
    alias.generation = 100_000;
    // ALLOC: the configured register scratch used to seed the fixture.
    let mut scratch = vec![0; MAX_POINT_IN_TIME_BYTES];
    r.descriptors()
        .create_alias(&alias, 1, &mut scratch)
        .expect("seed stream");
    let _other = budget
        .try_reserve(Pool::RequestBodies, 50 << 20)
        .expect("another request is using part of the pool");

    r.rounds.reset(Duration::ZERO);
    let reply = call(&r, "GET", "/_data_stream/logs-large", None);
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert_eq!(json(&reply)["error"]["type"], "circuit_breaking_exception");
    assert_eq!(r.rounds.calls().len(), 1, "{}", r.rounds.detail());
}
