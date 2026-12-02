//! Tests; compiled only under `#[cfg(test)]` from the parent module.

#[cfg(test)]
use super::*;

/// `body` filtered by `spec`, fed `chunk` bytes at a time.
fn run(spec: &str, body: &str, chunk: usize) -> String {
    let mut f = Filter::parse(spec).expect("parses").expect("a filter");
    let mut out = Vec::new();
    for piece in body.as_bytes().chunks(chunk) {
        f.feed(piece, &mut out).expect("feeds");
    }
    f.finish(&mut out).expect("finishes");
    String::from_utf8(out).expect("UTF-8")
}

/// `run` at every chunk size from 1 to 7 and whole, each giving the same.
fn filter(spec: &str, body: &str) -> String {
    let whole = run(spec, body, body.len().max(1));
    for chunk in 1..8 {
        assert_eq!(run(spec, body, chunk), whole, "chunk {chunk}");
    }
    whole
}

const SEARCH: &str = r#"{"took":3,"timed_out":false,"_shards":{"total":1,"successful":1},"hits":{"total":{"value":2,"relation":"eq"},"max_score":1.0,"hits":[{"_index":"a","_id":"1","_source":{"t":"x\"y","n":[1,2]}},{"_index":"a","_id":"2","_source":{"t":"z"}}]}}"#;

#[test]
fn a_named_path_keeps_its_value_whole_and_drops_the_rest() {
    assert_eq!(filter("took", SEARCH), r#"{"took":3}"#);
    assert_eq!(
        filter("hits.total", SEARCH),
        r#"{"hits":{"total":{"value":2,"relation":"eq"}}}"#
    );
    assert_eq!(
        filter("took,_shards.total", SEARCH),
        r#"{"took":3,"_shards":{"total":1}}"#
    );
}

#[test]
fn arrays_are_looked_through_and_strings_keep_their_escapes() {
    assert_eq!(
        filter("hits.hits._id", SEARCH),
        r#"{"hits":{"hits":[{"_id":"1"},{"_id":"2"}]}}"#
    );
    assert_eq!(
        filter("hits.hits._source.t", SEARCH),
        r#"{"hits":{"hits":[{"_source":{"t":"x\"y"}},{"_source":{"t":"z"}}]}}"#
    );
    assert_eq!(
        filter("hits.hits._source.n", SEARCH),
        r#"{"hits":{"hits":[{"_source":{"n":[1,2]}}]}}"#
    );
}

#[test]
fn globs_and_double_stars_match_as_stock_matches_them() {
    assert_eq!(
        filter("_sh*.succ*", SEARCH),
        r#"{"_shards":{"successful":1}}"#
    );
    assert_eq!(filter("**._id", SEARCH), filter("hits.hits._id", SEARCH));
    assert_eq!(
        filter("hits.*.value", SEARCH),
        r#"{"hits":{"total":{"value":2}}}"#
    );
    assert_eq!(filter("**", SEARCH), filter("*", SEARCH));
    let all: serde_json::Value = serde_json::from_str(&filter("*", SEARCH)).expect("JSON");
    let src: serde_json::Value = serde_json::from_str(SEARCH).expect("JSON");
    assert_eq!(all, src);
    assert!(glob("a*b*c", "aXbYc"));
    assert!(!glob("a*b", "aXc"));
    assert!(glob("*", ""));
    assert!(glob("é*", "éa"));
}

#[test]
fn nothing_kept_is_an_empty_object_or_array() {
    assert_eq!(filter("nope", SEARCH), "{}");
    assert_eq!(filter("hits.nope", SEARCH), "{}");
    assert_eq!(filter("nope", r#"[{"a":1}]"#), "[]");
    assert_eq!(
        filter("a", r#"[{"a":1},{"b":2},{"a":[]}]"#),
        r#"[{"a":1},{"a":[]}]"#
    );
    assert_eq!(
        filter("a.b", r#"{"a":"long string skipped","c":{"a":1}}"#),
        "{}"
    );
}

#[test]
fn long_strings_stream_in_pieces_kept_or_skipped() {
    let long = "q".repeat(20_000);
    let body = format!(r#"{{"skip":"{long}","keep":"{long}","k":1}}"#);
    assert_eq!(
        run("keep,k", &body, 4096),
        format!(r#"{{"keep":"{long}","k":1}}"#)
    );
}

#[test]
fn an_exclusion_or_a_list_past_its_bounds_is_refused_and_an_empty_one_is_no_filter() {
    assert!(Filter::parse("-took").is_err());
    let many = vec!["a"; MAX_PATHS + 1].join(",");
    assert!(Filter::parse(&many).is_err());
    let deep = vec!["a"; MAX_SEGMENTS + 1].join(".");
    assert!(Filter::parse(&deep).is_err());
    assert!(Filter::parse("").expect("parses").is_none());
    assert!(Filter::parse(" , ").expect("parses").is_none());
}

#[test]
fn a_body_that_is_not_json_is_an_error() {
    let mut f = Filter::parse("a").expect("parses").expect("a filter");
    let mut out = Vec::new();
    assert!(f.feed(b"{\"a\":", &mut out).is_ok());
    assert!(f.finish(&mut out).is_err());
}
