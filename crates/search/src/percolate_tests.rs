//! Tests of the stored query lookup in a source and of the bytes a search
//! reserves; compiled only under `#[cfg(test)]`. The pass itself is tested
//! end to end in crates/node/tests/it/percolate.rs.

use super::*;

#[test]
fn a_dotted_field_is_found_however_the_source_splits_it() {
    let source =
        json::parse(br#"{"a":{"b.c":{"q":1}},"x.y":{"q":2},"top":{"q":3}}"#).expect("json");
    let at = |path: &str| at_path(&source, path).map(Json::to_json);
    assert_eq!(at("a.b.c").as_deref(), Some(r#"{"q":1}"#));
    assert_eq!(at("x.y").as_deref(), Some(r#"{"q":2}"#));
    assert_eq!(at("top").as_deref(), Some(r#"{"q":3}"#));
    assert_eq!(at("a.b"), None);
    assert_eq!(at("nope.q"), None);
}

#[test]
fn a_search_reserves_each_percolate_query_s_segment_and_matches() {
    let query = parse_stored(
        r#"{"bool":{"must":{"percolate":{"field":"q","document":{"a":"x"}}},"filter":{"percolate":{"field":"q","documents":[{"a":"y"},{"a":"z"}]}}}}"#,
    )
    .expect("query");
    let docs = ["{\"a\":\"x\"}".to_owned()];
    let two = ["{\"a\":\"y\"}".to_owned(), "{\"a\":\"z\"}".to_owned()];
    let segments = estimate_bytes(&records(&docs)).saturating_add(estimate_bytes(&records(&two)));
    let batches = 2 * crate::percolate_candidates::BATCH_RESERVED;
    assert_eq!(reserved(Some(&query), 0, 10, false), segments + batches);
    assert_eq!(
        reserved(Some(&query), 1_000, 0, false),
        segments + batches + 2 * 1_000 * BYTES_A_STORED_QUERY
    );
    assert_eq!(reserved(None, 1_000, 10, false), 0);
    let plain = parse_stored(r#"{"match_all":{}}"#).expect("query");
    assert_eq!(reserved(Some(&plain), 1_000, 10, false), 0);
    // The slots of each hit the window can hold, at most the shard's.
    let slots = |docs: usize| crate::percolate_slots::BYTES_A_HIT + 4 * docs;
    assert_eq!(
        reserved(Some(&query), 1_000, 10, false) - reserved(Some(&query), 1_000, 0, false),
        10 * (slots(1) + slots(2))
    );
    assert_eq!(
        reserved(Some(&query), 3, 10, false) - reserved(Some(&query), 3, 0, false),
        3 * (slots(1) + slots(2))
    );
    // With highlighting, the plan's copy of every given document.
    let copy = |d: &[String]| {
        d.iter()
            .map(|d| d.len() + std::mem::size_of::<String>())
            .sum::<usize>()
    };
    assert_eq!(
        reserved(Some(&query), 3, 10, true) - reserved(Some(&query), 3, 10, false),
        copy(&docs) + copy(&two)
    );
}

#[test]
fn a_percolate_is_unscored_under_a_filter_must_not_or_constant_score() {
    let p = |name: &str| {
        format!(r#"{{"percolate":{{"field":"q","document":{{"a":"x"}},"name":"{name}"}}}}"#)
    };
    let query = parse_stored(&format!(
        r#"{{"bool":{{
            "must":[{must},{{"constant_score":{{"filter":{cs}}}}}],
            "should":[{{"dis_max":{{"queries":[{dm}]}}}},{{"function_score":{{"query":{fs}}}}}],
            "filter":[{{"bool":{{"must":[{deep}]}}}}],
            "must_not":[{{"bool":{{"should":[{not}]}}}}]}}}}"#,
        must = p("must"),
        cs = p("cs"),
        dm = p("dm"),
        fs = p("fs"),
        deep = p("deep"),
        not = p("not"),
    ))
    .expect("query");
    let mut got: Vec<(String, bool)> = nodes(&query, false)
        .iter()
        .map(|(n, scored)| (n.name.clone().unwrap_or_default(), *scored))
        .collect();
    got.sort();
    let want = [
        ("cs", false),
        ("deep", false),
        ("dm", true),
        ("fs", true),
        ("must", true),
        ("not", false),
    ];
    assert_eq!(got, want.map(|(n, s)| (n.to_owned(), s)).to_vec());
    let root = parse_stored(&p("root")).expect("query");
    assert!(nodes(&root, false)[0].1, "the root is scored");
    // A named query scored on its own scores what it holds.
    let named = parse_stored(&format!(
        r#"{{"bool":{{"filter":[{{"bool":{{"must":[{}],"_name":"n"}}}}]}}}}"#,
        p("named")
    ))
    .expect("query");
    assert!(!nodes(&named, false)[0].1);
    assert!(nodes(&named, true)[0].1, "include_named_queries_score");
}
