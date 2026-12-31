//! Tests of leaf fields: parse, merge, multi-fields and `copy_to`.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json;

use super::*;
use crate::types;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

fn members(text: &str) -> Members {
    match json::parse(text.as_bytes()).unwrap() {
        Json::Obj(m) => m,
        other => panic!("not an object: {other:?}"),
    }
}

fn keyword(text: &str) -> Result<Field> {
    Field::parse(
        &ctx(),
        types::leaf("keyword").unwrap(),
        "keyword",
        "k",
        "o",
        members(text),
    )
}

#[test]
fn a_field_knows_its_path_and_values() {
    let f = keyword(r#"{"ignore_above":3,"copy_to":"a","fields":{"x":{"type":"long"}}}"#).unwrap();
    assert_eq!((f.simple.as_str(), f.full.as_str()), ("k", "o.k"));
    assert_eq!(f.copy_to, ["a"]);
    assert_eq!(f.multi[0].full, "o.k.x");
    assert_eq!(f.value("ignore_above").map(Val::int), Some(3));
    assert!(f.value("nope").is_none());
    assert_eq!(join("", "a"), "a");
    assert!(format!("{:?}", f.ty).contains("keyword"));
}

#[test]
fn deprecated_parameters_are_dropped_and_nulls_refused() {
    let f = keyword(r#"{"index_options":"docs"}"#).unwrap();
    let b = Field::parse(
        &ctx(),
        types::leaf("binary").unwrap(),
        "binary",
        "b",
        "",
        members(r#"{"index":true,"similarity":"x"}"#),
    )
    .unwrap();
    assert_eq!(b.values.len(), b.ty.params.len());
    assert_eq!(
        keyword(r#"{"ignore_above":null}"#).unwrap_err().message,
        "[ignore_above] on mapper [k] of type [keyword] must not have a [null] value"
    );
    drop(f);
}

#[test]
fn multi_fields_merge_by_name_and_keep_their_order() {
    let c = ctx();
    let a = keyword(r#"{"fields":{"x":{"type":"long"},"y":{"type":"keyword"}}}"#).unwrap();
    let b =
        keyword(r#"{"fields":{"y":{"type":"keyword","ignore_above":4},"z":{"type":"keyword"}}}"#)
            .unwrap();
    let merged = a.merge(&c, &b).unwrap();
    let names: Vec<&str> = merged.multi.iter().map(|m| m.simple.as_str()).collect();
    assert_eq!(names, ["x", "y", "z"]);
    assert!(keyword(r#"{"fields":[]}"#).unwrap().multi.is_empty());
    for t in ["nested", "alias"] {
        let err = keyword(&format!(r#"{{"fields":{{"x":{{"type":"{t}"}}}}}}"#)).unwrap_err();
        assert_eq!(
            err.message,
            format!("Type [{t}] cannot be used in multi field")
        );
    }
}
