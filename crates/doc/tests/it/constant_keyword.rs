//! docs/specs/constant-keyword: a keyword whose value is in the mapping.

use oss_doc::document;
use oss_doc::mapping::{Mapping, ParseOptions};

fn mapping(body: &str) -> Result<Mapping, String> {
    Mapping::parse(body.as_bytes()).map_err(|e| format!("{e:?}"))
}

const M: &str =
    r#"{"properties":{"k":{"type":"constant_keyword","value":"web"},"n":{"type":"keyword"}}}"#;

// AC-1
#[test]
fn a_constant_keyword_needs_a_string_value_and_nothing_else() {
    let m = mapping(M).expect("mapping");
    assert!(
        m.to_json()
            .contains(r#""k":{"type":"constant_keyword","value":"web"}"#),
        "{}",
        m.to_json()
    );
    let e = mapping(r#"{"properties":{"k":{"type":"constant_keyword"}}}"#).unwrap_err();
    assert!(e.contains("missing required parameter [value]"), "{e}");
    let e = mapping(r#"{"properties":{"k":{"type":"constant_keyword","value":3}}}"#).unwrap_err();
    assert!(e.contains("expected to be a string value"), "{e}");
    let e =
        mapping(r#"{"properties":{"k":{"type":"constant_keyword","value":"a","index":false}}}"#)
            .unwrap_err();
    assert!(e.contains("unknown parameter [index]"), "{e}");
}

// AC-2
#[test]
fn a_document_carries_the_value_or_is_refused() {
    let m = mapping(M).expect("mapping");
    for source in [r#"{"n":"a"}"#, r#"{"k":"web","n":"a"}"#] {
        let doc = document::parse(&m, "1", source.as_bytes()).expect(source);
        let kinds: Vec<_> = doc.fields.iter().filter(|(n, _)| n == "k").collect();
        assert_eq!(kinds.len(), 1, "{source}: {:?}", doc.fields);
    }
    for source in [r#"{"k":"db"}"#, r#"{"k":null}"#] {
        assert!(
            document::parse(&m, "1", source.as_bytes()).is_err(),
            "{source}"
        );
    }
}

// AC-3
#[test]
fn the_value_cannot_be_changed_by_a_merge() {
    let a = mapping(M).expect("a");
    let b = mapping(r#"{"properties":{"k":{"type":"constant_keyword","value":"db"}}}"#).expect("b");
    let e = a.merge(&b).map(|_| ()).unwrap_err();
    assert!(
        format!("{e:?}").contains("Cannot update parameter [value] from [web] to [db]"),
        "{e:?}"
    );
    assert!(a.merge(&a).is_ok());
}

// AC-5
#[test]
fn a_constant_keyword_inside_a_nested_object_is_refused() {
    let nested = |body: &str| {
        let options = ParseOptions {
            nested: true,
            ..ParseOptions::default()
        };
        Mapping::parse_with(body.as_bytes(), options).map_err(|e| format!("{e:?}"))
    };
    for body in [
        r#"{"properties":{"n":{"type":"nested","properties":{"k":{"type":"constant_keyword","value":"a"}}}}}"#,
        r#"{"properties":{"n":{"type":"nested","properties":{"o":{"properties":{"k":{"type":"constant_keyword","value":"a"}}}}}}}"#,
    ] {
        let e = nested(body).unwrap_err();
        assert!(e.contains("inside a nested object"), "{body}: {e}");
    }
    let plain =
        r#"{"properties":{"o":{"properties":{"k":{"type":"constant_keyword","value":"a"}}}}}"#;
    assert!(nested(plain).is_ok());
}
