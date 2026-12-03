//! docs/specs/multi-terms-agg AC-8: a `multi_terms` reserves the
//! combinations its fields' values can make on the shard, not the bucket
//! limit's worth, so it runs within the test's 16 MiB request budget.

use crate::support::{request, start};

// AC-8
#[test]
fn a_multi_terms_over_a_small_index_reserves_what_its_values_make() {
    let node = start();
    let body =
        r#"{"size":0,"aggs":{"t":{"multi_terms":{"terms":[{"field":"tag"},{"field":"year"}]}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    let text = r.text();
    assert_eq!(r.status, 200, "{text}");
    // Tags animal, animal, manual, food, animal by years 2001, 2002, 2010, 2002, 1999.
    assert!(
        text.contains(
            r#""buckets":[{"key":["animal",1999],"key_as_string":"animal|1999","doc_count":1}"#
        ),
        "{text}"
    );
    assert_eq!(text.matches(r#""doc_count":1}"#).count(), 5, "{text}");
}
