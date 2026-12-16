//! Tests of the collapse window; compiled only under `#[cfg(test)]`.

use super::{MAX_CANDIDATES, grow};

#[test]
fn the_window_grows_by_four_to_the_cap_and_no_further() {
    assert_eq!(grow(10, MAX_CANDIDATES), Some(40));
    assert_eq!(grow(30_000, MAX_CANDIDATES), Some(MAX_CANDIDATES));
    assert_eq!(grow(MAX_CANDIDATES, MAX_CANDIDATES), None);
    assert_eq!(grow(usize::MAX, 5), None);
}

#[test]
fn a_keyword_with_a_normalizer_collapses_as_a_keyword() {
    use super::{ValueKind, plan};
    use crate::dsl::parse_chunks;
    use crate::mapping::Mapping;
    let mapping = Mapping::from_json(
        r#"{"properties":{"k":{"type":"keyword","normalizer":"lowercase"},"t":{"type":"text"}}}"#,
    )
    .expect("mapping");
    let source = |field: &str| {
        parse_chunks([format!(r#"{{"collapse":{{"field":"{field}"}}}}"#).as_bytes()]).expect("body")
    };
    let planned = plan(&source("k"), &mapping)
        .expect("served")
        .expect("a plan");
    assert!(matches!(planned.kind, ValueKind::Term));
    assert!(plan(&source("t"), &mapping).is_err());
}
