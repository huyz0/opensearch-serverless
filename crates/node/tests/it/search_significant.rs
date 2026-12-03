//! docs/specs/significant-terms-agg: a `significant_terms` under a top-level
//! `sampler` or `filter`, as a search through HTTP.

use crate::support::{request, start};

fn post(body: &str) -> (u16, String) {
    let node = start();
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

/// The object `"name":{...}` in `text`, the first one written.
fn object<'a>(text: &'a str, name: &str) -> &'a str {
    let key = format!(r#""{name}":{{"#);
    let start = text
        .find(&key)
        .unwrap_or_else(|| panic!("{name} in {text}"))
        + key.len()
        - 1;
    let mut depth = 0usize;
    for (i, c) in text[start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[start..=start + i];
                }
            }
            _ => {}
        }
    }
    panic!("an unclosed object in {text}")
}

const SIG: &str = r#""s":{"significant_terms":{"field":"tag","min_doc_count":1}}"#;
const OLD: &str = r#"{"range":{"year":{"lt":2005}}}"#;

#[test]
fn under_a_sampler_or_a_filter_it_is_the_answer_over_their_documents() {
    let (status, top) = post(&format!(r#"{{"size":0,"query":{OLD},"aggs":{{{SIG}}}}}"#));
    assert_eq!(status, 200, "{top}");
    let want = object(&top, "s");
    assert!(want.contains(r#""buckets":[{"key":"#), "{top}");
    for body in [
        format!(r#"{{"size":0,"aggs":{{"f":{{"filter":{OLD},"aggs":{{{SIG}}}}}}}}}"#),
        format!(
            r#"{{"size":0,"query":{OLD},"aggs":{{"f":{{"sampler":{{"shard_size":100}},"aggs":{{{SIG}}}}}}}}}"#
        ),
    ] {
        let (status, text) = post(&body);
        assert_eq!(status, 200, "{body}: {text}");
        assert_eq!(object(&text, "s"), want, "{body}: {text}");
    }
    // Deeper, or under an aggregation of several buckets, it stays refused.
    let (status, text) = post(&format!(
        r#"{{"size":0,"aggs":{{"t":{{"terms":{{"field":"tag"}},"aggs":{{{SIG}}}}}}}}}"#
    ));
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("sub-aggregation"), "{text}");
}
