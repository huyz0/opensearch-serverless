//! Tests of the `collapse` parser; compiled only under `#[cfg(test)]`.

use super::collapse::Collapse;
use super::parse_chunks;

fn parse(body: &str) -> Result<Option<Collapse>, crate::failure::Failure> {
    let text = format!(r#"{{"collapse":{body}}}"#);
    parse_chunks([text.as_bytes()])
        .map(|s| s.collapse)
        .map_err(super::DslError::into_failure)
}

#[test]
fn a_field_is_read_and_the_group_bound_is_checked() {
    let c = parse(r#"{"field":"tag","max_concurrent_group_searches":4}"#)
        .expect("parses")
        .expect("a collapse");
    assert_eq!(c.field, "tag");
}

#[test]
fn what_stock_refuses_is_refused_as_stock_does() {
    for (body, message) in [
        (r#"{}"#, "Required [field]"),
        (r#"{"field":""}"#, "field name is null or empty"),
        (
            r#"{"field":"a","max_concurrent_group_searches":0}"#,
            "maxConcurrentGroupRequests` must be positive",
        ),
        (r#"{"field":"a","x":1}"#, "[collapse] unknown field [x]"),
        (
            r#"{"field":"a","inner_hits":{"size":1}}"#,
            "[collapse] [inner_hits] needs a [name]",
        ),
        (
            r#"{"field":"a","inner_hits":[1]}"#,
            "Invalid token in inner_hits array",
        ),
        (
            r#"{"field":"a","inner_hits":[{"name":"n"},{"name":"n"}]}"#,
            "[inner_hits] already contains an entry for key [n]",
        ),
    ] {
        let reason = parse(body).expect_err("fails").reason;
        assert!(reason.ends_with(message), "{body}: {reason}");
    }
}

// AC-8
#[test]
fn inner_hits_are_one_object_or_an_array_of_them() {
    let one = parse(r#"{"field":"tag","inner_hits":{"name":"n","size":2}}"#)
        .expect("parses")
        .expect("a collapse");
    assert_eq!(one.inner_hits.len(), 1);
    assert_eq!(one.inner_hits[0].name.as_deref(), Some("n"));
    assert_eq!(one.inner_hits[0].size, 2);
    let two = parse(r#"{"field":"tag","inner_hits":[{"name":"a"},{"name":"b","from":1}]}"#)
        .expect("parses")
        .expect("a collapse");
    assert_eq!(two.inner_hits.len(), 2);
    assert_eq!(two.inner_hits[1].from, 1);
    let none = parse(r#"{"field":"tag"}"#)
        .expect("parses")
        .expect("a collapse");
    assert!(none.inner_hits.is_empty());
}
