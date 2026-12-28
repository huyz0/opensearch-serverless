//! docs/specs/index-mapping-limits: the three mapping limits an index may set.

use oss_doc::document::parse;
use oss_doc::mapping::{Limits, Mapping, ParseOptions};

fn mapping(text: &str) -> Mapping {
    Mapping::parse(text.as_bytes()).expect("mapping")
}

fn limited(total_fields: usize, depth: usize, nested_fields: usize) -> Limits {
    Limits {
        total_fields,
        depth,
        nested_fields,
        ..Limits::default()
    }
}

fn props(n: usize) -> String {
    let fields: Vec<String> = (0..n)
        .map(|i| format!(r#""f{i}":{{"type":"keyword"}}"#))
        .collect();
    format!(r#"{{"properties":{{{}}}}}"#, fields.join(","))
}

// AC-1
#[test]
fn total_fields_limit_applies_to_parse_merge_and_dynamic_growth() {
    let wide = props(1500);
    let refused = Mapping::parse(wide.as_bytes()).unwrap_err();
    assert_eq!(
        refused.reason,
        "Limit of total fields [1000] has been exceeded"
    );
    let m = Mapping::parse_limited(
        wide.as_bytes(),
        ParseOptions::default(),
        false,
        limited(1500, 20, 100),
    )
    .expect("raised limit");
    let more = mapping(r#"{"properties":{"extra":{"type":"long"}}}"#);
    assert_eq!(
        m.merge(&more).unwrap_err().reason,
        "Limit of total fields [1500] has been exceeded"
    );
    let roomy = Mapping::parse_limited(
        props(1500).as_bytes(),
        ParseOptions::default(),
        false,
        limited(1502, 20, 100),
    )
    .unwrap();
    assert!(roomy.merge(&more).is_ok());
    // Dynamic growth while parsing a document keeps the mapping's limit.
    let base = Mapping::default().with_limits(limited(3, 20, 100));
    assert!(parse(&base, "x", br#"{"a":1,"b":2,"c":3}"#).is_ok());
    let e = parse(&base, "x", br#"{"a":1,"b":2,"c":3,"d":4}"#).unwrap_err();
    assert_eq!(e.reason, "Limit of total fields [3] has been exceeded");
    // A default mapping still stops at 1,000.
    let body: Vec<String> = (0..1001).map(|i| format!("\"f{i}\":{i}")).collect();
    let e = parse(
        &Mapping::default(),
        "x",
        format!("{{{}}}", body.join(",")).as_bytes(),
    )
    .unwrap_err();
    assert_eq!(e.reason, "Limit of total fields [1000] has been exceeded");
    let wider = Mapping::default().with_limits(limited(1001, 20, 100));
    assert!(parse(&wider, "x", format!("{{{}}}", body.join(",")).as_bytes()).is_ok());
}

#[test]
fn depth_limit_applies_to_mappings_objects_and_arrays() {
    let deep = |n: usize| {
        (0..n).fold(r#"{"type":"keyword"}"#.to_string(), |inner, i| {
            format!(r#"{{"properties":{{"o{i}":{inner}}}}}"#)
        })
    };
    let at_three = deep(3);
    let over = deep(4);
    let l3 = limited(1000, 3, 100);
    assert!(
        Mapping::parse_limited(at_three.as_bytes(), ParseOptions::default(), false, l3).is_ok()
    );
    let e =
        Mapping::parse_limited(over.as_bytes(), ParseOptions::default(), false, l3).unwrap_err();
    assert!(
        e.reason
            .starts_with("Limit of mapping depth [3] has been exceeded due to object field ["),
        "{e:?}"
    );
    let m = Mapping::default().with_limits(l3);
    let object = |n: usize| (0..n).fold("1".to_string(), |inner, _| format!(r#"{{"a":{inner}}}"#));
    assert!(parse(&m, "x", object(3).as_bytes()).is_ok());
    let e = parse(&m, "x", object(4).as_bytes()).unwrap_err();
    assert!(
        e.caused_by
            .is_some_and(|c| c.reason.contains("allowed limit of [3]")),
    );
    let array = |n: usize| format!(r#"{{"z":{}1{}}}"#, "[".repeat(n), "]".repeat(n));
    assert!(parse(&m, "x", array(3).as_bytes()).is_ok());
    assert!(parse(&m, "x", array(4).as_bytes()).is_err());
    // The default keeps twenty.
    assert!(parse(&Mapping::default(), "x", object(20).as_bytes()).is_ok());
    assert!(parse(&Mapping::default(), "x", object(21).as_bytes()).is_err());
}

#[test]
fn nested_fields_limit_counts_nested_objects() {
    let nested = |n: usize| {
        let fields: Vec<String> = (0..n)
            .map(|i| format!(r#""n{i}":{{"type":"nested"}}"#))
            .collect();
        format!(r#"{{"properties":{{{}}}}}"#, fields.join(","))
    };
    let options = ParseOptions {
        nested: true,
        ..ParseOptions::default()
    };
    assert!(
        Mapping::parse_limited(nested(2).as_bytes(), options, false, limited(1000, 20, 2)).is_ok()
    );
    let e = Mapping::parse_limited(nested(3).as_bytes(), options, false, limited(1000, 20, 2))
        .unwrap_err();
    assert_eq!(e.reason, "Limit of nested fields [2] has been exceeded");
    assert!(
        Mapping::parse_limited(nested(3).as_bytes(), options, false, limited(1000, 20, 0)).is_err()
    );
}

#[test]
fn a_replayed_document_is_held_to_no_limit() {
    let m = Mapping::default().with_limits(limited(1, 1, 0));
    let body = br#"{"a":1,"b":{"c":2},"d":3}"#;
    assert!(parse(&m, "x", body).is_err());
    assert!(oss_doc::document::parse_admitted_with_knn(&m, "x", body, true).is_ok());
}
