//! `alias` fields: accepted with a valid `path`, echoed, and refused on a write.

use oss_doc::document;
use oss_doc::mapping::{Mapping, ParseOptions};

const NESTED: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: None,
    knn_models: false,
    nested: true,
    geo: false,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn parse(json: &str) -> Result<Mapping, String> {
    Mapping::parse_with(json.as_bytes(), NESTED).map_err(|e| format!("{e:?}"))
}

// docs/specs/field-alias
#[test]
fn an_alias_is_echoed_listed_and_read_back() {
    let m = parse(
        r#"{"properties":{"host":{"properties":{"name":{"type":"keyword"}}},"hostname":{"type":"alias","path":"host.name"}}}"#,
    )
    .unwrap();
    assert!(
        m.to_json()
            .contains(r#""hostname":{"type":"alias","path":"host.name"}"#)
    );
    assert_eq!(
        m.aliases(),
        [("hostname".to_owned(), "host.name".to_owned())]
    );
    assert_eq!(Mapping::from_descriptor(Some(&m.to_json())).unwrap(), m);
}

// docs/specs/field-alias
#[test]
fn a_bad_alias_path_is_refused_with_the_stock_message() {
    for (json, why) in [
        (
            r#"{"properties":{"a":{"type":"alias"}}}"#,
            "The [path] property must be specified for field [a].",
        ),
        (
            r#"{"properties":{"a":{"type":"alias","path":"nope"}}}"#,
            "an alias must refer to an existing field in the mapping.",
        ),
        (
            r#"{"properties":{"k":{"type":"keyword"},"a":{"type":"alias","path":"k"},"b":{"type":"alias","path":"a"}}}"#,
            "an alias cannot refer to another alias.",
        ),
        (
            r#"{"properties":{"n":{"type":"nested","properties":{"x":{"type":"keyword"}}},"a":{"type":"alias","path":"n.x"}}}"#,
            "same nested scope",
        ),
        (
            r#"{"properties":{"t":{"type":"text","fields":{"a":{"type":"alias","path":"t"}}}}}"#,
            "cannot be used in multi field",
        ),
    ] {
        let e = parse(json).unwrap_err();
        assert!(e.contains(why), "{json}: {e}");
    }
}

// docs/specs/field-alias
#[test]
fn a_merge_checks_the_alias_against_the_merged_mapping() {
    let base = Mapping::parse(br#"{"properties":{"k":{"type":"keyword"}}}"#).unwrap();
    let ok = Mapping::parse(br#"{"properties":{"a":{"type":"alias","path":"k"}}}"#);
    // On its own the alias has no target; merged it has.
    assert!(ok.is_err());
    let both = Mapping::parse(
        br#"{"properties":{"k":{"type":"keyword"},"a":{"type":"alias","path":"k"}}}"#,
    )
    .unwrap();
    assert!(
        base.merge(&both)
            .unwrap()
            .to_json()
            .contains(r#""a":{"type":"alias","path":"k"}"#)
    );
}

// docs/specs/field-alias
#[test]
fn a_document_may_not_write_to_an_alias() {
    let m = Mapping::parse(
        br#"{"properties":{"k":{"type":"keyword"},"a":{"type":"alias","path":"k"}}}"#,
    )
    .unwrap();
    let ok = document::parse(&m, "1", br#"{"k":"x"}"#).unwrap();
    assert_eq!(ok.fields.len(), 1);
    let e = document::parse(&m, "1", br#"{"a":"x"}"#).unwrap_err();
    assert!(
        format!("{e:?}").contains("Cannot write to a field alias [a]."),
        "{e:?}"
    );
}
