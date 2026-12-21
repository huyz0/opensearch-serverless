//! docs/specs/node-index-mapping-get: reading an index's mapping back.

use super::*;

#[test]
fn field_defaults_refuse_mixed_vectors_without_a_partial_answer() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    create(
        &r,
        "vec",
        Some(
            r#"{"mappings":{"properties":{"a":{"type":"keyword"},"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}"#,
        ),
    );
    let before = ops(&r);
    let reply = call(&r, "GET", "/vec/_mapping/field/*?include_defaults", None);
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("knn_vector"));
    assert!(!reply.text().contains("ignore_above"));
    assert_one_get(&r, &before);
    assert_eq!(call(&r, "GET", "/vec/_mapping/field/*", None).status, 200);
}

#[test]
fn field_defaults_charge_each_multi_field_before_rendering() {
    use oss_mem::Pool;
    let budget = MemoryBudget::new(&support::budget_config());
    let r = rig_with(&budget, BUF);
    create(
        &r,
        "logs",
        Some(
            r#"{"mappings":{"properties":{"t":{"type":"text","fields":{"raw":{"type":"keyword"}}}}}}"#,
        ),
    );
    let len = record(&r, "logs").unwrap().2.unwrap().len();
    let pool = Pool::RequestBodies;
    let exact = BUF + len * 64 + 2048 + 40 + 2 * 8192;
    let path = "/logs/_mappings/field/t?include_defaults";
    for (available, status) in [(exact - 1, 429), (exact, 200)] {
        let _held = budget
            .try_reserve(pool, budget.available(pool) - available)
            .unwrap();
        let reply = call(&r, "GET", path, None);
        assert_eq!(reply.status, status, "{}", reply.text());
        assert_eq!(reply.text().contains("ignore_above"), status == 200);
    }
}

#[test]
fn field_defaults_expand_core_types_for_one_get() {
    let r = rig();
    create(
        &r,
        "logs",
        Some(
            r#"{"mappings":{"properties":{
        "title":{"type":"text","analyzer":"simple","search_analyzer":"keyword","fields":{"raw":{"type":"keyword","ignore_above":128}}},
        "summary":{"type":"text","analyzer":"whitespace"},
        "plain":{"type":"text"},
        "scaled":{"type":"scaled_float","scaling_factor":100},
        "n":{"type":"integer","coerce":false,"null_value":4},
        "flag":{"type":"boolean","null_value":false},
        "time":{"type":"date","format":"epoch_millis"},
        "addr":{"type":"ip"},"data":{"type":"binary"}
    }}}"#,
        ),
    );
    let plain = call(&r, "GET", "/logs/_mapping/field/title", None).text();
    assert!(!plain.contains("doc_values"), "{plain}");
    let before = ops(&r);
    let reply = call(
        &r,
        "GET",
        "/logs/_mapping/field/*?include_defaults=true",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_one_get(&r, &before);
    let body = parsed(&reply.text());
    let all = &body["logs"]["mappings"];
    let field = |name: &str| &all[name]["mapping"][name];
    let title = field("title");
    assert_eq!(
        *field("scaled"),
        parsed(
            r#"{"type":"scaled_float","index":true,"doc_values":true,"store":false,"ignore_malformed":false,"meta":{},"scaling_factor":100.0,"coerce":true,"null_value":null,"skip_list":false}"#
        )
    );
    assert_eq!(
        *field("plain"),
        parsed(
            r#"{"type":"text","boost":1.0,"index":true,"store":false,"meta":{},"index_options":"positions","term_vector":"no","norms":true,"analyzer":"default","search_analyzer":"default","search_quote_analyzer":"default","similarity":null,"eager_global_ordinals":false,"position_increment_gap":-1,"fielddata":false,"fielddata_frequency_filter":{"min":0.0,"max":2147483647.0,"min_segment_size":0},"index_prefixes":null,"index_phrases":false}"#
        )
    );
    assert_eq!(title["search_quote_analyzer"], "keyword");
    assert_eq!(field("summary")["search_analyzer"], "whitespace");
    assert_eq!(field("summary")["search_quote_analyzer"], "whitespace");
    assert_eq!(
        title["fielddata_frequency_filter"],
        parsed(r#"{"min":0.0,"max":2147483647.0,"min_segment_size":0}"#)
    );
    let raw = &title["fields"]["raw"];
    assert_eq!(raw, &all["title.raw"]["mapping"]["raw"]);
    assert_eq!(
        *raw,
        parsed(
            r#"{"type":"keyword","index":true,"doc_values":true,"store":false,"null_value":null,"eager_global_ordinals":false,"ignore_above":128,"index_options":"docs","norms":false,"similarity":null,"use_similarity":false,"normalizer":"default","split_queries_on_whitespace":false,"boost":1.0,"meta":{}}"#
        )
    );
    assert_eq!(
        *field("n"),
        parsed(
            r#"{"type":"integer","index":true,"doc_values":true,"store":false,"skip_list":false,"ignore_malformed":false,"coerce":false,"null_value":4,"meta":{}}"#
        )
    );
    assert_eq!(
        *field("flag"),
        parsed(
            r#"{"type":"boolean","meta":{},"boost":1.0,"doc_values":true,"index":true,"null_value":false,"store":false}"#
        )
    );
    assert_eq!(
        *field("time"),
        parsed(
            r#"{"type":"date","index":true,"doc_values":true,"store":false,"skip_list":false,"format":"epoch_millis","print_format":"strict_date_optional_time","locale":"","null_value":null,"ignore_malformed":false,"boost":1.0,"meta":{}}"#
        )
    );
    assert_eq!(
        *field("addr"),
        parsed(
            r#"{"type":"ip","index":true,"doc_values":true,"store":false,"ignore_malformed":false,"null_value":null,"meta":{}}"#
        )
    );
    assert_eq!(
        *field("data"),
        parsed(r#"{"type":"binary","meta":{},"store":false,"doc_values":false}"#)
    );
    assert_eq!(
        plain,
        call(
            &r,
            "GET",
            "/logs/_mapping/field/title?include_defaults=false",
            None
        )
        .text()
    );
}

pub(super) fn assert_one_get(r: &Rig, before: &[(S3Op, u64)]) {
    for &op in &S3Op::ALL {
        let previous = before
            .iter()
            .find(|(kind, _)| *kind == op)
            .map_or(0, |(_, n)| *n);
        assert_eq!(
            r.store.meter().count(op).checked_sub(previous),
            Some(u64::from(op == S3Op::Get)),
            "{op:?}"
        );
    }
}

#[test]
fn metadata_selectors_charge_expansion_to_the_request_pool() {
    use oss_mem::Pool;
    let budget = MemoryBudget::new(&support::budget_config());
    let r = rig_with(&budget, BUF);
    create(&r, "logs", Some(&format!(r#"{{"mappings":{MAPPING}}}"#)));
    let bytes = record(&r, "logs").expect("index").2.expect("mapping").len();
    let pool = Pool::RequestBodies;
    let available = budget.available(pool);
    let one = BUF + bytes * 64 + 2048 + 40;
    let held = budget
        .try_reserve(pool, available - one)
        .expect("leave room for one leaf");
    let reply = call(&r, "GET", "/logs/_mapping/field/n,n", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let reply = call(&r, "GET", "/logs/_mapping/field/*", None);
    assert_eq!(reply.status, 429, "{}", reply.text());
    drop(held);
    assert_eq!(call(&r, "GET", "/logs/_mapping/field/*", None).status, 200);
}

#[test]
fn metadata_selectors_match_leaf_paths_once_for_one_get() {
    let r = rig();
    create(
        &r,
        "logs",
        Some(
            r#"{"mappings":{"properties":{"obj":{"properties":{"title":{"type":"text","fields":{"raw":{"type":"keyword"}}},"count":{"type":"long"}}},"other":{"type":"keyword"}}}}"#,
        ),
    );
    let before = ops(&r);
    let reply = call(
        &r,
        "GET",
        "/logs/_mapping/field/obj,obj.*t*e,*raw,obj.title,nope",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        parsed(&reply.text()),
        parsed(
            r#"{"logs":{"mappings":{
        "obj.title":{"full_name":"obj.title","mapping":{"title":{"type":"text","fields":{"raw":{"type":"keyword"}}}}},
        "obj.title.raw":{"full_name":"obj.title.raw","mapping":{"raw":{"type":"keyword"}}}
    }}}"#
        )
    );
    assert_one_get(&r, &before);
    let middle = call(&r, "GET", "/logs/_mapping/field/obj.*t*e", None);
    let matched = parsed(&middle.text());
    assert_eq!(
        matched["logs"]["mappings"]
            .as_object()
            .expect("only title")
            .len(),
        1
    );
    assert_eq!(
        matched["logs"]["mappings"]["obj.title"]["full_name"],
        "obj.title"
    );
    let all = call(&r, "GET", "/logs/_mappings/field/*", None);
    let body = parsed(&all.text());
    assert_eq!(
        body["logs"]["mappings"].as_object().expect("fields").len(),
        4 + 11
    );
    assert_eq!(
        body["logs"]["mappings"]["obj.count"]["mapping"]["count"]["type"],
        "long"
    );
    for selector in ["obj", "absent*", "*%3Fw"] {
        let none = call(&r, "GET", &format!("/logs/_mapping/field/{selector}"), None);
        assert_eq!(none.text(), r#"{"logs":{"mappings":{}}}"#);
    }
}

#[test]
fn metadata_selectors_reject_bad_flags_before_storage() {
    let r = rig();
    for path in [
        "_mapping?local=no",
        "_mapping/field/t?include_defaults=1",
        "_settings?flat_settings=on",
        "_settings/uuid?ignore_unavailable=wrong",
        "_mappings?allow_no_indices=2",
        "_mapping/field/t?include_type_name=typo",
    ] {
        let reply = call(&r, "GET", &format!("/logs/{path}"), None);
        assert_eq!(reply.status, 400, "{path}: {}", reply.text());
        assert!(reply.text().contains("only [true] or [false]"));
    }
    assert!(ops(&r).is_empty());
    create(&r, "logs", Some(&format!(r#"{{"mappings":{MAPPING}}}"#)));
    let blank = call(
        &r,
        "GET",
        "/logs/_mapping/field/n?include_defaults=%20",
        None,
    );
    assert_eq!(blank.status, 200, "{}", blank.text());
    assert_eq!(
        blank.text(),
        call(
            &r,
            "GET",
            "/logs/_mapping/field/n?include_defaults=false",
            None
        )
        .text()
    );
}

const MAPPING: &str = r#"{"properties":{"n":{"type":"integer"},"t":{"type":"keyword"}}}"#;

fn parsed(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("json")
}

fn create(r: &Rig, name: &str, body: Option<&str>) {
    assert_eq!(call(r, "PUT", &format!("/{name}"), body).status, 200);
}

// AC-1
#[test]
fn a_get_answers_the_stored_mapping_under_the_index_name() {
    let r = rig();
    create(&r, "logs", Some(&format!(r#"{{"mappings":{MAPPING}}}"#)));
    for path in ["/logs/_mapping", "/logs/_mappings"] {
        let reply = call(&r, "GET", path, None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        let want = parsed(&format!(r#"{{"logs":{{"mappings":{MAPPING}}}}}"#));
        assert_eq!(parsed(&reply.text()), want, "{path}");
    }
}

// AC-2
#[test]
fn an_index_with_no_mapping_answers_an_empty_one() {
    let r = rig();
    create(&r, "bare", None);
    let reply = call(&r, "GET", "/bare/_mapping", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(parsed(&reply.text()), parsed(r#"{"bare":{"mappings":{}}}"#));
}

// AC-3
#[test]
fn what_is_not_an_index_is_refused_before_it_costs_more_than_a_read() {
    let r = rig();
    create(&r, "logs", None);
    let alias = oss_format::AliasRecord::new("a", &["logs"]);
    let mut buf = vec![0u8; BUF];
    r.descriptors
        .create_alias(&alias, 1, &mut buf)
        .expect("alias");
    let wild = call(&r, "GET", "/log*/_mapping", None).text();
    assert!(wild.contains("use an alias"), "{wild}");
    let plain = call(&r, "GET", "/nothing/_mapping", None).text();
    assert!(!plain.contains("use an alias"), "{plain}");
    for name in ["nothing", "a", "logs,other", "log*"] {
        let reply = call(&r, "GET", &format!("/{name}/_mapping"), None);
        assert_eq!(reply.status, 404, "{name}: {}", reply.text());
        assert!(
            reply
                .text()
                .contains(r#""type":"index_not_found_exception""#),
            "{}",
            reply.text()
        );
        assert!(
            reply
                .text()
                .contains(&format!(r#""reason":"no such index [{name}]"#))
                && reply.text().contains(&format!(r#""index":"{name}""#)),
            "{}",
            reply.text()
        );
    }
    let before: u64 = ops(&r).iter().map(|(_, n)| n).sum();
    assert_eq!(call(&r, "GET", "/_all/_mapping", None).status, 501);
    let after: u64 = ops(&r).iter().map(|(_, n)| n).sum();
    assert!(after - before <= 1, "{:?}", ops(&r));
}

// AC-5
#[test]
fn a_get_is_one_read() {
    let r = rig();
    create(&r, "logs", Some(&format!(r#"{{"mappings":{MAPPING}}}"#)));
    let before = ops(&r);
    assert_eq!(call(&r, "GET", "/logs/_mapping", None).status, 200);
    let spent: u64 =
        ops(&r).iter().map(|(_, n)| n).sum::<u64>() - before.iter().map(|(_, n)| n).sum::<u64>();
    assert_eq!(spent, 1, "{:?}", ops(&r));
    assert!(ops(&r).iter().all(|(op, _)| *op != S3Op::List));
}

// AC-6
#[test]
fn the_parameters_the_java_consumes_are_accepted() {
    let r = rig();
    create(&r, "logs", None);
    let query = "local=true&include_defaults=true&ignore_unavailable=true&allow_no_indices=true&expand_wildcards=open&master_timeout=1s&cluster_manager_timeout=1s&timeout=1s&wait_for_active_shards=1&include_type_name=false&flat_settings=true";
    let reply = call(&r, "GET", &format!("/logs/_mapping?{query}"), None);
    assert_eq!(reply.status, 200, "{}", reply.text());
}

#[test]
fn core_options_metadata_fields() {
    let r = rig();
    create(
        &r,
        "logs",
        Some(r#"{"mappings":{"_routing":{"required":true}}}"#),
    );
    let before = ops(&r);
    let reply = call(
        &r,
        "GET",
        "/logs/_mapping/field/_id,_rout*,_index,_source?include_defaults=true",
        None,
    );
    let body = parsed(&reply.text());
    let fields = &body["logs"]["mappings"];
    assert_eq!(fields["_source"]["mapping"], parsed("{}"));
    assert_eq!(fields["_id"]["mapping"], parsed("{}"));
    assert_eq!(fields["_index"]["full_name"], "_index");
    assert_eq!(fields["_routing"]["mapping"]["_routing"]["required"], true);
    assert_one_get(&r, &before);
}
