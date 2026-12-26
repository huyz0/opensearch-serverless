//! Tests of which requests name indices a route node may send to Java.

use oss_rest::Method::{Delete, Get, Head, Post, Put};

use super::named;

fn names(method: oss_rest::Method, path: &str) -> Option<Vec<String>> {
    named(method, path).map(|n| n.into_iter().map(|c| c.into_owned()).collect())
}

#[test]
fn reads_of_concrete_names_are_candidates() {
    assert_eq!(names(Get, "/logs/_search"), Some(vec!["logs".into()]));
    assert_eq!(names(Head, "/logs"), Some(vec!["logs".into()]));
    assert_eq!(names(Get, "/logs"), Some(vec!["logs".into()]));
    assert_eq!(names(Get, "/logs/_doc/1"), Some(vec!["logs".into()]));
    assert_eq!(
        names(Post, "/a,b/_search"),
        Some(vec!["a".into(), "b".into()])
    );
    assert_eq!(names(Post, "/logs/_count"), Some(vec!["logs".into()]));
    assert_eq!(
        names(Get, "/my%2Dlogs/_mapping"),
        Some(vec!["my-logs".into()])
    );
}

#[test]
fn root_routes_and_expressions_are_never_candidates() {
    for path in [
        "/",
        "",
        "/_cluster/health",
        "/_cat/indices",
        "/_bulk",
        "/_search",
        "/_all/_search",
        "/log*/_search",
        "/lo?s/_search",
        "/a,-b/_search",
        "/-b/_search",
        "/<logs-{now/d}>/_search",
        "/%3Clogs%3E/_search",
        "/remote:logs/_search",
        "/a,,b/_search",
        "/%ZZ/_search",
        "//_search",
        "/.kibana/_search",
        "/.opendistro-job/_doc/1",
        "/logs/_msearch",
        "/logs/_mget",
    ] {
        assert_eq!(names(Get, path), None, "{path}");
    }
}

#[test]
fn writes_and_creates_stay_local() {
    assert_eq!(names(Put, "/logs"), None, "a create is unlisted");
    assert_eq!(names(Put, "/logs/_doc/1"), None);
    assert_eq!(names(Post, "/logs/_doc"), None);
    assert_eq!(names(Post, "/logs/_bulk"), None);
    assert_eq!(names(Post, "/logs/_update/1"), None);
    assert_eq!(names(Delete, "/logs"), None);
    assert_eq!(names(Delete, "/logs/_doc/1"), None);
    assert_eq!(names(Post, "/logs/_delete_by_query"), None);
    assert_eq!(
        names(Post, "/logs/_search/point_in_time"),
        None,
        "a PIT is made"
    );
    assert_eq!(names(Post, "/logs/_msearch"), None);
    assert_eq!(names(Post, "/logs/_explain/1"), Some(vec!["logs".into()]));
    assert_eq!(
        names(Post, "/logs/_validate/query"),
        Some(vec!["logs".into()])
    );
    assert_eq!(names(Post, "/logs/_count/x"), None);
}
