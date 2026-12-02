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
fn a_list_past_its_bounds_is_refused_and_an_empty_one_is_no_filter() {
    let many = vec!["a"; MAX_PATHS + 1].join(",");
    assert!(Filter::parse(&many).is_err());
    let deep = vec!["a"; MAX_SEGMENTS + 1].join(".");
    assert!(Filter::parse(&deep).is_err());
    assert!(Filter::parse("").expect("parses").is_none());
    assert!(Filter::parse(" , ").expect("parses").is_none());
    assert!(Filter::parse("-").expect("parses").is_none());
}

#[test]
fn an_exclusion_drops_what_it_names_and_wins_over_an_include() {
    assert_eq!(
        filter("-hits", SEARCH),
        r#"{"took":3,"timed_out":false,"_shards":{"total":1,"successful":1}}"#
    );
    assert_eq!(
        filter("-hits.hits,-_shards.total,-took", SEARCH),
        r#"{"timed_out":false,"_shards":{"successful":1},"hits":{"total":{"value":2,"relation":"eq"},"max_score":1.0}}"#
    );
    assert_eq!(
        filter("hits.hits,-**._source", SEARCH),
        r#"{"hits":{"hits":[{"_index":"a","_id":"1"},{"_index":"a","_id":"2"}]}}"#
    );
    // Pruned to nothing by an exclude, a kept object stays, empty.
    assert_eq!(
        filter("-a.b", r#"{"a":{"b":1},"c":[{"b":2}]}"#),
        r#"{"a":{},"c":[{"b":2}]}"#
    );
    assert_eq!(filter("-*", SEARCH), "{}");
}

#[test]
fn source_includes_and_excludes_filter_a_stored_document() {
    let doc = br#"{"a":1,"b":{"c":2,"d":3},"e":"x"}"#;
    let apply = |inc: &[&str], exc: &[&str]| {
        let mut out = Vec::new();
        Filter::new(inc, exc)
            .expect("bounds")
            .expect("a filter")
            .apply(doc, &mut out)
            .expect("filters");
        String::from_utf8(out).expect("UTF-8")
    };
    assert_eq!(apply(&["b.c", "e"], &[]), r#"{"b":{"c":2},"e":"x"}"#);
    assert_eq!(apply(&[], &["b.d"]), r#"{"a":1,"b":{"c":2},"e":"x"}"#);
    assert_eq!(apply(&["b"], &["b.c"]), r#"{"b":{"d":3}}"#);
    assert_eq!(apply(&["b*"], &[]), r#"{"b":{"c":2,"d":3}}"#);
    assert!(Filter::new(&[], &[]).expect("bounds").is_none());
}

#[test]
fn a_body_that_is_not_json_is_an_error() {
    let mut f = Filter::parse("a").expect("parses").expect("a filter");
    let mut out = Vec::new();
    assert!(f.feed(b"{\"a\":", &mut out).is_ok());
    assert!(f.finish(&mut out).is_err());
}

// docs/specs/filter-path AC-10
#[test]
fn a_glob_of_many_stars_over_a_long_name_matches_in_linear_steps() {
    let name = "a".repeat(64 << 10);
    let pattern = format!("{}b", "*a".repeat(20));
    let started = std::time::Instant::now();
    assert!(!glob(&pattern, &name));
    assert!(glob(&format!("{}*", "*a".repeat(20)), &name));
    assert!(!glob(&format!("{}X", "*".repeat(30)), &name));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}
