//! Tests of objects, nested objects and dotted names.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json;

use super::*;
use crate::types;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

fn object(text: &str) -> Result<Object> {
    let Json::Obj(mut m) = json::parse(text.as_bytes()).unwrap() else {
        panic!()
    };
    Object::parse(&ctx(), "o", "", &mut m)
}

fn written(o: &Object) -> String {
    let mut out = Out::new();
    out.begin_object();
    o.write(&ctx(), &mut out, |_| {});
    out.end_object();
    out.finish()
}

#[test]
fn object_options_parse_and_write_as_java_does() {
    let o = object(r#"{"type":"object","dynamic":"false","enabled":false,"include_in_all":true,"properties":[]}"#).unwrap();
    assert_eq!(
        written(&o),
        r#"{"o":{"type":"object","dynamic":"false","enabled":false}}"#
    );
    let n = object(r#"{"type":"nested","include_in_parent":true}"#).unwrap();
    assert_eq!(
        written(&n),
        r#"{"o":{"type":"nested","include_in_parent":true}}"#
    );
    let err = object(r#"{"type":"long"}"#).unwrap_err();
    assert_eq!(
        err.message,
        "Trying to parse an object but has a different type [long] for [o]"
    );
    for refused in [
        r#"{"disable_objects":true}"#,
        r#"{"composite":{}}"#,
        r#"{"derived":{"d":{}}}"#,
    ] {
        assert_eq!(
            object(refused).unwrap_err().kind,
            Kind::Unsupported,
            "{refused}"
        );
    }
}

#[test]
fn merging_needs_objects_on_both_sides() {
    let c = ctx();
    let o = Mapper::Object(object("{}").unwrap());
    let f = Mapper::Field(
        Field::parse(
            &c,
            types::leaf("long").unwrap(),
            "long",
            "o",
            "",
            Vec::new(),
        )
        .unwrap(),
    );
    let Mapper::Object(inner) = &o else { panic!() };
    assert_eq!(
        inner.merge(&c, &f).unwrap_err().message,
        "can't merge a non object mapping [o] with an object mapping"
    );
    assert_eq!(
        f.merge(&c, &o).unwrap_err().message,
        "can't merge a non object mapping [o] with an object mapping"
    );
    assert_eq!(o.simple(), "o");
}

#[test]
fn includes_already_reaching_the_root_are_fixed() {
    let mut root = object(
        r#"{"properties":{"a":{"type":"nested","include_in_root":true,"properties":{"b":{"type":"nested","include_in_parent":true,"include_in_root":true}}}}}"#,
    )
    .unwrap();
    root.fix_redundant_includes(true);
    assert_eq!(
        written(&root),
        r#"{"o":{"properties":{"a":{"type":"nested","include_in_root":true,"properties":{"b":{"type":"nested","include_in_parent":true}}}}}}"#
    );
}
