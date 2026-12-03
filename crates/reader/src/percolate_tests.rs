//! Tests of the stored query lookup in a source and of the bytes a search
//! reserves; compiled only under `#[cfg(test)]`. The pass itself is tested
//! end to end in crates/node/tests/percolate.rs.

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
    assert_eq!(reserved(Some(&query), 0), segments);
    assert_eq!(
        reserved(Some(&query), 1_000),
        segments + 2 * 1_000 * BYTES_A_STORED_QUERY
    );
    assert_eq!(reserved(None, 1_000), 0);
    let plain = parse_stored(r#"{"match_all":{}}"#).expect("query");
    assert_eq!(reserved(Some(&plain), 1_000), 0);
}

// Candidates doubled, the prefetch's range and slice, matches doubled, their
// split copy and a segment's local numbers.
const _: () = assert!(BYTES_A_STORED_QUERY >= 2 * 4 + 16 + 16 + 2 * 8 + 8 + 4);
