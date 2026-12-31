//! Tests of the type name, `MappingLookup` and `DocumentMapper.validate` checks.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json;

use super::*;
use crate::mapping::Source;

fn ctx(pairs: &[(&str, &str)]) -> IndexContext {
    IndexContext::from_settings("idx", pairs.iter().copied()).unwrap()
}

fn settle(c: &IndexContext, text: &str) -> Result<Mapping> {
    Mapping::parse(
        c,
        SINGLE_MAPPING_NAME,
        None,
        &json::parse(text.as_bytes()).unwrap(),
        Source::Update,
    )?
    .settle(c, Source::Update)
}

#[test]
fn type_names_are_checked_as_java_checks_them() {
    let long = "t".repeat(256);
    let cases = [
        ("", "InvalidTypeNameException: mapping type name is empty"),
        (
            long.as_str(),
            "InvalidTypeNameException: mapping type name [tttt",
        ),
        (
            "_x",
            "InvalidTypeNameException: mapping type name [_x] can't start with '_' unless it is called [_doc]",
        ),
        (
            "a#b",
            "InvalidTypeNameException: mapping type name [a#b] should not include '#' in it",
        ),
        (
            "a,b",
            "InvalidTypeNameException: mapping type name [a,b] should not include ',' in it",
        ),
        (
            ".a",
            "IllegalArgumentException: mapping type name [.a] must not start with a '.'",
        ),
    ];
    for (name, want) in cases {
        let got = type_name(name).unwrap_err().to_string();
        assert!(got.starts_with(want), "{name}: {got}");
    }
    assert!(type_name(&"t".repeat(255)).is_ok());
    assert!(
        long.len() == 256
            && type_name(&long)
                .unwrap_err()
                .message
                .ends_with("but was [256]")
    );
    type_name("_doc").unwrap();
    type_name("legacy").unwrap();
}

#[test]
fn copy_to_may_only_reach_the_current_nested_document_or_a_parent() {
    let c = ctx(&[]);
    let into_other = r#"{"properties":{"n":{"type":"nested","properties":{"a":{"type":"keyword","copy_to":"m.b"}}},"m":{"type":"nested","properties":{"b":{"type":"keyword"}}}}}"#;
    assert_eq!(
        settle(&c, into_other).unwrap_err().message,
        "Illegal combination of [copy_to] and [nested] mappings: [copy_to] may only copy data to the current nested \
         document or any of its parents, however one [copy_to] directive is trying to copy data from nested object [n] \
         to [m]"
    );
    let from_root = r#"{"properties":{"a":{"type":"keyword","copy_to":"m.b"},"m":{"type":"nested","properties":{"b":{"type":"keyword"}}}}}"#;
    assert!(
        settle(&c, from_root)
            .unwrap_err()
            .message
            .ends_with("from nested object [null] to [m]")
    );
    let to_parent = r#"{"properties":{"n":{"type":"nested","properties":{"i":{"type":"nested","properties":{"a":{"type":"keyword","copy_to":["n.b","top"]}}},"b":{"type":"keyword"}}},"top":{"type":"keyword"}}}"#;
    settle(&c, to_parent).unwrap();
    let same = r#"{"properties":{"n":{"type":"nested","properties":{"a":{"type":"keyword","copy_to":"n.b"},"b":{"type":"keyword"}}}}}"#;
    settle(&c, same).unwrap();
}

#[test]
fn a_sorted_index_refuses_nested_sort_fields() {
    let nested = r#"{"properties":{"n":{"type":"nested","properties":{"s":{"type":"long"},"o":{"properties":{"t":{"type":"long"}}}}},"top":{"type":"long"}}}"#;
    let c = ctx(&[("index.sort.field", "n.s")]);
    assert_eq!(
        settle(&c, nested).unwrap_err().message,
        "index sorting on nested fields is not supported: found nested sort field [n.s] in [idx]"
    );
    settle(
        &ctx(&[
            ("index.sort.field.0", "top"),
            ("index.sort.field.1", "n.o.t"),
        ]),
        nested,
    )
    .unwrap();
    let old = ctx(&[
        ("index.sort.field", "top"),
        ("index.version.created", "137227827"),
    ]);
    assert_eq!(
        settle(&old, nested).unwrap_err().message,
        "cannot have nested fields when index sort is activated"
    );
    let flat = r#"{"properties":{"top":{"type":"long"}}}"#;
    settle(&old, flat).unwrap();
}

#[test]
fn a_partitioned_index_needs_routing_required() {
    let c = ctx(&[("index.routing_partition_size", "2")]);
    assert_eq!(
        settle(&c, "{}").unwrap_err().message,
        "mapping type [_doc] must have routing required for partitioned index [idx]"
    );
    settle(&c, r#"{"_routing":{"required":true}}"#).unwrap();
}

#[test]
fn limits_count_text_subfields_and_check_object_names() {
    let c = ctx(&[("index.mapping.total_fields.limit", "1")]);
    let err = settle(
        &c,
        r#"{"properties":{"t":{"type":"text","index_phrases":true}}}"#,
    )
    .unwrap_err();
    assert_eq!(err.message, "Limit of total fields [1] has been exceeded");
    let c = ctx(&[("index.mapping.field_name_length.limit", "22")]);
    let err = settle(
        &c,
        r#"{"properties":{"abcdefghijklmnopqrstuvwx":{"properties":{}}}}"#,
    )
    .unwrap_err();
    assert_eq!(
        err.message,
        "Field name [abcdefghijklmnopqrstuvwx] is longer than the limit of [22] characters"
    );
}
