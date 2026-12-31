//! Tests of the parameters: their reads, writes, merges and checks.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use oss_doc::mapping::json::parse;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

#[test]
fn values_print_as_java_objects_do() {
    assert_eq!(Val::Float(1.0).java_string(), "1.0");
    assert_eq!(Val::Str(None).java_string(), "null");
    assert_eq!(
        Val::Strs(vec!["a".into(), "b".into()]).java_string(),
        "[a, b]"
    );
    assert_eq!(
        Val::Meta(vec![("a".into(), "1".into()), ("b".into(), "2".into())]).java_string(),
        "{a=1, b=2}"
    );
    assert_eq!(Val::Number(Some("5".into())).java_string(), "5");
    assert_eq!(Val::Explicit(true, false).java_string(), "true");
    assert_eq!(Val::Int(3).java_string(), "3");
}

#[test]
fn floats_compare_by_bits_and_kinds_never_match() {
    assert_eq!(Val::Float(f32::NAN), Val::Float(f32::NAN));
    assert_ne!(Val::Float(0.0), Val::Float(-0.0));
    assert_ne!(Val::Bool(true), Val::Explicit(true, true));
    assert_ne!(Val::Explicit(true, false), Val::Explicit(true, true));
    assert!(Val::Bool(true).flag());
    assert!(!Val::Int(1).flag());
    assert_eq!(Val::Bool(true).str(), None);
    assert_eq!(Val::Bool(true).int(), 0);
}

#[test]
fn values_write_as_xcontent_fields() {
    let mut out = Out::new();
    out.begin_object();
    Val::Float(2.0).write("f", &mut out);
    Val::Str(None).write("s", &mut out);
    Val::Number(Some("7".into())).write("n", &mut out);
    Val::Strs(vec!["x".into()]).write("l", &mut out);
    Val::Meta(vec![("k".into(), "v".into())]).write("m", &mut out);
    out.end_object();
    assert_eq!(
        out.finish(),
        r#"{"f":2.0,"s":null,"n":7,"l":["x"],"m":{"k":"v"}}"#
    );
}

#[test]
fn meta_is_checked_and_sorted() {
    let c = ctx();
    let Val::Meta(m) = parse_meta(&c, "f", &parse(br#"{"b":"2","a":"1"}"#).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(m, vec![("a".into(), "1".into()), ("b".into(), "2".into())]);
    let e = parse_meta(&c, "f", &parse(b"5").unwrap()).unwrap_err();
    assert_eq!(
        e.message,
        "[meta] must be an object, got Integer[5] for field [f]"
    );
    let e = parse_meta(&c, "f", &parse(br#"{"a":null}"#).unwrap()).unwrap_err();
    assert_eq!(e.message, "[meta] values can't be null (field [f])");
    let e = parse_meta(&c, "f", &parse(br#"{"a":1}"#).unwrap()).unwrap_err();
    assert_eq!(
        e.message,
        "[meta] values can only be strings, but got Integer[1] for field [f]"
    );
    let long_key = format!(r#"{{"{}":"v"}}"#, "k".repeat(256));
    assert!(parse_meta(&c, "f", &parse(long_key.as_bytes()).unwrap()).is_err());
    let long_value = format!(r#"{{"k":"{}"}}"#, "v".repeat(10_001));
    assert!(parse_meta(&c, "f", &parse(long_value.as_bytes()).unwrap()).is_err());
    let many: Vec<String> = (0..101).map(|i| format!(r#""k{i}":"v""#)).collect();
    let many = format!("{{{}}}", many.join(","));
    assert!(parse_meta(&c, "f", &parse(many.as_bytes()).unwrap()).is_err());
    // Each limit itself is allowed.
    let at_limits: Vec<String> = (0..99)
        .map(|i| format!(r#""k{i}":"v""#))
        .chain([format!(r#""{}":"{}""#, "k".repeat(255), "v".repeat(10_000))])
        .collect();
    let at_limits = format!("{{{}}}", at_limits.join(","));
    assert!(parse_meta(&c, "f", &parse(at_limits.as_bytes()).unwrap()).is_ok());
}

#[test]
fn restricted_strings_name_the_accepted_values() {
    assert!(
        restricted(
            &Val::Str(Some("docs".into())),
            "index_options",
            &["docs", "freqs"]
        )
        .is_ok()
    );
    let e = restricted(
        &Val::Str(Some("x".into())),
        "index_options",
        &["docs", "freqs"],
    )
    .unwrap_err();
    assert_eq!(
        e.message,
        "Unknown value [x] for field [index_options] - accepted values are [docs, freqs]"
    );
}

#[test]
fn a_parameter_is_written_when_its_check_says_so() {
    let c = ctx();
    let values = [Val::Bool(false), Val::Bool(true)];
    let mut out = Out::new();
    out.begin_object();
    INDEX.write_if(&c, 0, &values, &mut out);
    INDEX.write_if(&c, 1, &values, &mut out);
    Param::new("always", |_, _| Val::Bool(false), parse_bool)
        .checked(Check::Custom(|_, _, _| true))
        .write_if(&c, 0, &values, &mut out);
    out.end_object();
    assert_eq!(out.finish(), r#"{"index":false,"always":false}"#);
    assert!(INDEX.may_merge(&Val::Bool(true), &Val::Bool(true)));
    assert!(!INDEX.may_merge(&Val::Bool(true), &Val::Bool(false)));
    assert!(META.may_merge(
        &Val::Meta(vec![]),
        &Val::Meta(vec![("a".into(), "b".into())])
    ));
    assert_eq!(
        explicit("x", |_, _| Val::Explicit(false, false)).conflict_text(&Val::Explicit(true, true)),
        "true"
    );
}
