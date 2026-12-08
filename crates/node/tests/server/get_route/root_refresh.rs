use super::*;

use oss_blob::S3Op;
use oss_format::{AliasRecord, IndexRecord};
use oss_meta::{DeleteMode, DescriptorStore};

const REGISTER: usize = 1 << 16;

pub(super) fn legacy_remote(node: &str) -> Result<(), String> {
    if node == "node-4" {
        COUNTED_REFRESHES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return Ok(());
    }
    (node == "node-2")
        .then_some(())
        .ok_or_else(|| "no answer".to_owned())
}

pub(super) fn remote_outcome(node: &str) -> Result<(), oss_node::writer::RefreshFailure> {
    use oss_node::writer::RefreshFailure;
    if node == "node-6" {
        return Err(RefreshFailure::Failed(format!(
            "{}é tail",
            "a".repeat(1023)
        )));
    }
    if node == "node-5" {
        return Err(RefreshFailure::Failed(
            "injected owner refresh failure".to_owned(),
        ));
    }
    legacy_remote(node).map_err(RefreshFailure::Unavailable)
}

fn refresh_descriptors(store: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("refresh catalog")
}

pub(super) fn with_catalog(refresh: RefreshService, store: &Arc<Emulator>) -> RefreshService {
    let catalog = refresh_descriptors(store);
    // ALLOC: one register buffer for a small deployment catalog.
    let mut scratch = vec![0; REGISTER];
    for (name, shards) in [("docs", 1), ("wide", 3), ("remote", 2)] {
        let uuid = format!("{name}-uuid");
        catalog
            .create(&IndexRecord::new(name, &uuid, shards), 1, &mut scratch)
            .expect("catalog fixture");
    }
    refresh.with_catalog(catalog, REGISTER)
}

#[test]
fn both_root_refresh_methods_use_the_same_shard_publication() {
    let r = rig_with_refresh_catalog(true);
    put(&r, "/docs/_doc/a", r#"{"n":2}"#);
    assert_eq!(
        call(&r, "GET", "/docs/_doc/a?realtime=false", None).status,
        404
    );
    let refresh = call(&r, "POST", "/_refresh?index=docs", Some("{}"));
    assert_eq!(refresh.status, 200, "{}", refresh.text());
    assert_eq!(
        json_of(&refresh),
        json!({"_shards":{"total":1,"successful":1,"failed":0}})
    );
    assert_eq!(
        call(&r, "GET", "/docs/_doc/a?realtime=false", None).status,
        200
    );

    let root = call(&r, "GET", "/_refresh", None);
    assert_eq!(root.status, 200, "{}", root.text());
    assert_eq!(
        json_of(&root),
        json!({"_shards":{"total":6,"successful":6,"failed":0}})
    );
    let selected = call(&r, "GET", "/_refresh?index=d*,wide,docs", None);
    assert_eq!(selected.status, 200, "{}", selected.text());
    assert_eq!(json_of(&selected)["_shards"]["total"], 4);
}

#[test]
fn root_refresh_resolves_aliases_and_data_streams_by_key() {
    let r = rig_with_refresh_catalog(true);
    let descriptors = refresh_descriptors(&r.store);
    // ALLOC: one reusable register scratch for two test aliases.
    let mut scratch = vec![0; REGISTER];
    descriptors
        .create_alias(
            &AliasRecord::new("both", &["docs", "wide"]),
            1,
            &mut scratch,
        )
        .expect("alias");
    let mut stream = AliasRecord::new("stream", &["docs"]);
    stream.data_stream = true;
    stream.generation = 1;
    descriptors
        .create_alias(&stream, 1, &mut scratch)
        .expect("stream");
    let meter = r.store.meter().count(S3Op::List);
    let selector = call(&r, "GET", "/_refresh?index=both,stream", None);
    assert_eq!(selector.status, 200, "{}", selector.text());
    assert_eq!(json_of(&selector)["_shards"]["total"], 4);
    assert_eq!(r.store.meter().count(S3Op::List), meter);
}

#[test]
fn root_refresh_checks_options_and_bounded_catalog_before_shard_calls() {
    let r = rig_with_refresh_catalog(true);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    let bad = call(&r, "GET", "/_refresh?ignore_unavailable=bogus", None);
    assert_eq!(bad.status, 400);
    let error = &json_of(&bad)["error"];
    assert_eq!(
        error["reason"],
        "Could not convert [ignore_unavailable] to boolean"
    );
    assert_eq!(error["caused_by"]["type"], "illegal_argument_exception");
    assert_eq!(counts(), before);

    let empty = call(&r, "GET", "/_refresh?expand_wildcards=none", None);
    assert_eq!(empty.status, 200);
    assert_eq!(json_of(&empty)["_shards"]["total"], 0);
    assert_eq!(counts(), before);
    let required = call(
        &r,
        "GET",
        "/_refresh?expand_wildcards=none&allow_no_indices=false",
        None,
    );
    assert_eq!(required.status, 404);
    assert_eq!(
        json_of(&required)["error"]["resource.type"],
        "index_expression"
    );
    assert_eq!(counts(), before);
    let missing = call(&r, "GET", "/_refresh?index=missing", None);
    assert_eq!(missing.status, 404);
    assert_eq!(
        json_of(&missing)["error"]["resource.type"],
        "index_or_alias"
    );
    let ignored = call(
        &r,
        "GET",
        "/_refresh?index=missing&ignore_unavailable=true",
        None,
    );
    assert_eq!(ignored.status, 200);
    assert_eq!(json_of(&ignored)["_shards"]["total"], 0);

    let descriptors = refresh_descriptors(&r.store);
    // ALLOC: one register buffer for the shard limit and truncated catalog fixtures.
    let mut scratch = vec![0; REGISTER];
    descriptors
        .create(
            &IndexRecord::new("too-wide", "too-wide", 1025),
            1,
            &mut scratch,
        )
        .expect("oversized refresh plan descriptor");
    let before = counts();
    let refused = call(&r, "GET", "/_refresh?index=too-wide", None);
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("a refresh can contact at most 1024 shards")
    );
    for ((op, before), after) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
        assert_eq!(after - before, u64::from(op == S3Op::Get), "{op:?}");
    }

    for n in 0..257 {
        let name = format!("cap-{n}");
        descriptors
            .create(&IndexRecord::new(&name, &name, 1), 1, &mut scratch)
            .expect("descriptor");
    }
    let before = counts();
    let refused = call(&r, "GET", "/_refresh?index=cap-*", None);
    assert_eq!(refused.status, 429, "{}", refused.text());
    for ((op, before), after) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
        assert_eq!(after - before, u64::from(op == S3Op::List), "{op:?}");
    }
}

#[test]
fn disabling_wildcard_expansion_preserves_stock_multiterm_missing_errors() {
    let r = rig_with_refresh_catalog(true);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    for index in ["docs,missing-*", "missing-*,docs", "docs,missing"] {
        let before = counts();
        let result = call(
            &r,
            "GET",
            &format!("/_refresh?index={index}&expand_wildcards=none"),
            None,
        );
        assert_eq!(result.status, 404, "{}", result.text());
        assert_eq!(
            json_of(&result)["error"]["resource.type"],
            "index_expression"
        );
        for ((op, before), after) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
            assert_eq!(
                after - before,
                u64::from(op == S3Op::Get) * if index.contains('*') { 1 } else { 2 },
                "{op:?}"
            );
        }
    }
    for options in [
        "expand_wildcards=closed",
        "expand_wildcards=none&ignore_unavailable=true",
    ] {
        let result = call(
            &r,
            "GET",
            &format!("/_refresh?index=docs,missing-*&{options}"),
            None,
        );
        assert_eq!(result.status, 200, "{}", result.text());
        assert_eq!(json_of(&result)["_shards"]["total"], 1);
    }
    for name in ["missing", "missing-*"] {
        let target = format!("/_refresh?index={name}&expand_wildcards=none");
        let empty = call(&r, "GET", &target, None);
        assert_eq!(empty.status, 200, "{}", empty.text());
        assert_eq!(json_of(&empty)["_shards"]["total"], 0);
        let required = call(&r, "GET", &format!("{target}&allow_no_indices=false"), None);
        assert_eq!(required.status, 404, "{}", required.text());
        assert_eq!(
            json_of(&required)["error"]["resource.type"],
            "index_expression"
        );
    }
}

#[test]
fn root_refresh_distinguishes_an_unavailable_owner_from_a_failed_refresh() {
    let r = rig_with_refresh_catalog(true);
    let catalog = refresh_descriptors(&r.store);
    let mut scratch = vec![0; REGISTER];
    for (name, shards) in [("dead", 1), ("broken", 2)] {
        catalog
            .create(&IndexRecord::new(name, name, shards), 1, &mut scratch)
            .expect("index");
    }
    let absent = call(&r, "GET", "/_refresh?index=dead,docs", None);
    assert_eq!(absent.status, 200, "{}", absent.text());
    assert_eq!(
        json_of(&absent),
        json!({"_shards":{"total":2,"successful":1,"failed":0}})
    );
    let failed = call(&r, "POST", "/_refresh?index=broken,dead,docs", None);
    assert_eq!(failed.status, 500, "{}", failed.text());
    assert_eq!(
        json_of(&failed),
        json!({
            "_shards": {
                "total":4,"successful":1,"failed":2,"failures":[{
                    "index":"broken","shard":0,"status":"INTERNAL_SERVER_ERROR",
                    "reason":{"type":"exception","reason":"injected owner refresh failure"}
                }]
            }
        })
    );
}

pub(super) fn owner_of(index: &IndexInfo, shard: u32) -> Owner {
    if index.name == "docs-private" || (index.name == "remote" && shard == 1) {
        Owner::Node("node-2".into())
    } else if index.name == "counted" {
        Owner::Node("node-4".into())
    } else if index.name == "broken-long" {
        Owner::Node("node-6".into())
    } else if matches!(index.name.as_str(), "dead" | "broken") {
        Owner::Node(
            if index.name == "dead" {
                "node-3"
            } else {
                "node-5"
            }
            .into(),
        )
    } else {
        Owner::Local
    }
}

#[test]
fn root_refresh_combines_wildcard_prefixes_and_honors_hidden_indices_and_exclusions() {
    let r = rig_with_refresh_catalog(true);
    let catalog = refresh_descriptors(&r.store);
    let mut scratch = vec![0; REGISTER];
    let mut hidden = IndexRecord::new("docs-private", "docs-private", 1);
    hidden.settings = br#"{"index.hidden":true}"#;
    catalog
        .create(&hidden, 1, &mut scratch)
        .expect("hidden index");
    let before = r.store.meter().count(S3Op::List);
    let only_docs = call(&r, "GET", "/_refresh?index=d*,w*,-wide", None);
    assert_eq!(only_docs.status, 200, "{}", only_docs.text());
    assert_eq!(json_of(&only_docs)["_shards"]["total"], 1);
    assert_eq!(r.store.meter().count(S3Op::List) - before, 1);

    let expanded = call(
        &r,
        "GET",
        "/_refresh?index=d*,w*,-wide&expand_wildcards=open,hidden",
        None,
    );
    assert_eq!(expanded.status, 200, "{}", expanded.text());
    assert_eq!(json_of(&expanded)["_shards"]["total"], 2);
    assert_eq!(json_of(&expanded)["_shards"]["successful"], 2);
}

#[test]
fn root_refresh_rejects_bad_index_and_expansion_before_object_storage() {
    let r = rig_with_refresh_catalog(true);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    let expansion = call(&r, "GET", "/_refresh?expand_wildcards=bogus", None);
    assert_eq!(expansion.status, 400);
    assert_eq!(
        json_of(&expansion)["error"]["reason"],
        "No valid expand wildcard value [bogus]"
    );
    let bad = call(&r, "GET", "/_refresh?index=_invalid", None);
    assert_eq!(bad.status, 400);
    assert_eq!(
        json_of(&bad)["error"]["type"],
        "invalid_index_name_exception"
    );
    assert_eq!(json_of(&bad)["error"]["index"], "_invalid");
    let expression = ["docs"; 65].join(",");
    let over = call(&r, "GET", &format!("/_refresh?index={expression}"), None);
    assert_eq!(over.status, 429, "{}", over.text());
    assert!(over.text().contains("at most 64 terms"));
    assert_eq!(counts(), before);

    let missing = call(
        &r,
        "GET",
        "/_refresh?index=missing&ignore_unavailable=true&allow_no_indices=false",
        None,
    );
    assert_eq!(missing.status, 404);
    assert_eq!(
        json_of(&missing)["error"]["resource.type"],
        "index_expression"
    );
}

#[test]
fn root_refresh_refuses_an_alias_with_too_many_members_before_resolving_them() {
    let r = rig_with_refresh_catalog(true);
    let catalog = refresh_descriptors(&r.store);
    let names = (0..257).map(|n| format!("member-{n}")).collect::<Vec<_>>();
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let mut scratch = vec![0; REGISTER];
    catalog
        .create_alias(&AliasRecord::new("large-alias", &names), 1, &mut scratch)
        .expect("alias");
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    let reply = call(&r, "GET", "/_refresh?index=large-alias", None);
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert!(reply.text().contains("at most 256 concrete indices"));
    for ((op, before), after) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
        assert_eq!(after - before, u64::from(op == S3Op::Get), "{op:?}");
    }
}

#[test]
fn root_refresh_bounds_each_failure_reason_at_a_utf8_boundary() {
    let r = rig_with_refresh_catalog(true);
    let catalog = refresh_descriptors(&r.store);
    let mut scratch = vec![0; REGISTER];
    for name in ["broken", "broken-long"] {
        catalog
            .create(&IndexRecord::new(name, name, 1), 1, &mut scratch)
            .expect("index");
    }
    let reply = call(&r, "GET", "/_refresh?index=broken,broken-long", None);
    assert_eq!(reply.status, 500, "{}", reply.text());
    let body = json_of(&reply);
    let failures = body["_shards"]["failures"].as_array().expect("failures");
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0]["index"], "broken");
    assert_eq!(failures[1]["index"], "broken-long");
    assert_eq!(failures[1]["reason"]["reason"], "a".repeat(1023));
}

#[test]
fn refresh_makes_every_shard_visible_and_counts_them() {
    let r = rig();
    for i in 0..9 {
        put(&r, &format!("/wide/_doc/{i}"), r#"{"n":1}"#);
    }
    for i in 0..9 {
        let t = format!("/wide/_doc/{i}?realtime=false");
        assert_eq!(call(&r, "GET", &t, None).status, 404);
    }
    for method in ["POST", "GET"] {
        let reply = call(&r, method, "/wide/_refresh", None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(
            json_of(&reply),
            json!({"_shards":{"total":3,"successful":3,"failed":0}})
        );
    }
    for i in 0..9 {
        let t = format!("/wide/_doc/{i}?realtime=false");
        assert_eq!(call(&r, "GET", &t, None).status, 200, "{i}");
    }
    assert_eq!(call(&r, "POST", "/nope/_refresh", None).status, 404);
}
