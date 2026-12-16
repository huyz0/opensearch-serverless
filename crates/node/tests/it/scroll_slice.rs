//! docs/specs/search-slice: a sliced scroll.

use super::{Scroll, ids, json, scroll_id, scroll_rig};

/// Every id a sliced scroll returns.
fn sliced(s: &Scroll, id: u32) -> Vec<String> {
    let body =
        format!(r#"{{"query":{{"term":{{"title":"brown"}}}},"slice":{{"id":{id},"max":2}}}}"#);
    let mut page = json(&s.call(
        "POST",
        "/compat-term/_search?scroll=1m&size=10",
        Some(&body),
    ));
    let mut seen = ids(&page);
    while !ids(&page).is_empty() {
        page = json(&s.next(&scroll_id(&page)));
        seen.extend(ids(&page));
    }
    seen
}

#[test]
fn the_slices_of_a_scroll_split_the_documents_whatever_the_shard() {
    let s = scroll_rig(2);
    let (zero, one) = (sliced(&s, 0), sliced(&s, 1));
    // Each shard holds the same two ids, and a slice keeps an id on every shard or on none.
    assert_eq!(zero.len() + one.len(), 4, "{zero:?} {one:?}");
    assert!(zero.iter().all(|id| !one.contains(id)), "{zero:?} {one:?}");
    assert!(
        zero.len() % 2 == 0 && one.len() % 2 == 0,
        "{zero:?} {one:?}"
    );
}

#[test]
fn a_slice_is_for_a_scroll_or_a_point_in_time_and_no_more_than_the_limit() {
    let s = scroll_rig(1);
    let plain = s.call(
        "POST",
        "/compat-term/_search",
        Some(r#"{"slice":{"id":0,"max":2}}"#),
    );
    assert_eq!(plain.status, 400, "{}", plain.text());
    assert!(
        plain.text().contains("search_exception"),
        "{}",
        plain.text()
    );
    assert!(
        plain
            .text()
            .contains("`slice` cannot be used outside of a scroll context or PIT context"),
        "{}",
        plain.text()
    );
    let wide = s.call(
        "POST",
        "/compat-term/_search?scroll=1m",
        Some(r#"{"slice":{"id":0,"max":1025}}"#),
    );
    assert_eq!(wide.status, 400, "{}", wide.text());
    assert!(
        wide.text()
            .contains("The number of slices [1025] is too large. It must be less than [1024]"),
        "{}",
        wide.text()
    );
    assert_eq!(s.captured(), 0);
}
