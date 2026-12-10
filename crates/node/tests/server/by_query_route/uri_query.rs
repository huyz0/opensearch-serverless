use super::*;

// docs/specs/node-delete-by-query AC-6
#[test]
fn q_and_its_companions_make_the_query_and_need_no_body() {
    let r = rig();
    let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(&r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let reply = call(
        &r,
        "POST",
        "/docs/_delete_by_query?q=n:1&df=title&default_operator=AND&lenient=true&analyze_wildcard=true",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(reply.text().contains(r#""deleted":2"#), "{}", reply.text());
    let queries = r.matches.queries.lock().unwrap();
    assert_eq!(
        queries[0],
        r#"{"query_string":{"query":"n:1","default_field":"title","analyze_wildcard":true,"lenient":true,"default_operator":"AND"}}"#
    );
}

// docs/specs/node-delete-by-query AC-6
#[test]
fn q_replaces_the_body_query_and_a_bodyless_request_without_it_is_refused() {
    let r = rig();
    let reply = call(&r, "POST", "/docs/_delete_by_query?q=x", Some(QUERY));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        r.matches.queries.lock().unwrap()[0],
        r#"{"query_string":{"query":"x","analyze_wildcard":false}}"#
    );
    let none = call(&r, "POST", "/docs/_delete_by_query", None);
    assert_eq!(none.status, 400, "{}", none.text());
    assert!(
        none.text().contains("request body is required"),
        "{}",
        none.text()
    );
    let bad = call(&r, "POST", "/docs/_delete_by_query?q=x&lenient=maybe", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text().contains("only [true] or [false]"),
        "{}",
        bad.text()
    );
}

// docs/specs/node-delete-by-query AC-7
#[test]
fn size_is_max_docs_and_the_scroll_parameters_change_nothing() {
    let r = rig();
    let hits: Vec<Hit> = ["a", "b", "c"].iter().map(|id| put(&r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let reply = call(
        &r,
        "POST",
        "/docs/_delete_by_query?size=2&scroll=5m&request_cache=true&stats=x&search_timeout=1s&ignore_unavailable=true&allow_no_indices=true&expand_wildcards=open&search_type=dfs_query_then_fetch",
        Some(QUERY),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(reply.text().contains(r#""deleted":2"#), "{}", reply.text());
    for (target, word) in [
        (
            "/docs/_delete_by_query?size=2&max_docs=3",
            "two different values",
        ),
        (
            "/docs/_delete_by_query?size=x",
            "Failed to parse int parameter [size]",
        ),
        (
            "/docs/_delete_by_query?search_type=scan",
            "No search type for [scan]",
        ),
        (
            "/docs/_delete_by_query?expand_wildcards=all",
            "expand_wildcards",
        ),
        (
            "/docs/_delete_by_query?not_a_parameter=1",
            "unrecognized parameter",
        ),
    ] {
        let bad = call(&r, "POST", target, Some(QUERY));
        assert_eq!(bad.status, 400, "{target}: {}", bad.text());
        assert!(bad.text().contains(word), "{target}: {}", bad.text());
    }
}

// docs/specs/node-delete-by-query AC-8
#[test]
fn routing_is_accepted_by_a_delete_and_an_update_by_query() {
    let r = rig();
    let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(&r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let reply = call(
        &r,
        "POST",
        "/docs/_delete_by_query?routing=a,b",
        Some(QUERY),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(reply.text().contains(r#""deleted":2"#), "{}", reply.text());
    assert!(
        r.matches.queries.lock().unwrap().len() == 1,
        "the one routed shard was searched"
    );
    let reindex = call(
        &r,
        "POST",
        "/_reindex?routing=a",
        Some(r#"{"source":{"index":"docs"},"dest":{"index":"dest"}}"#),
    );
    assert_eq!(
        reindex.status, 400,
        "a reindex's routing is a different thing"
    );
}
