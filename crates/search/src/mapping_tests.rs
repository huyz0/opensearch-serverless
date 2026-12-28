//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

fn ty(m: &Mapping, name: &str) -> Option<FieldType> {
    m.get(name).map(|f| f.ty.clone())
}

#[test]
fn only_the_root_routing_option_requires_routing() {
    let optional = Mapping::from_json(r#"{"_meta":{"required":true}}"#).expect("metadata");
    assert!(!optional.routing_required());
    let required =
        Mapping::from_json(r#"{"_doc":{"_routing":{"required":true}}}"#).expect("typed mapping");
    assert!(required.routing_required());
}

#[test]
fn types_objects_and_multi_fields() {
    let m = Mapping::from_json(
        r#"{"dynamic":"strict","properties":{"title":{"type":"text","fields":{"raw":{"type":"keyword"}}},
        "year":{"type":"integer"},"n":{"type":"long","index":false},"b":{"type":"byte"},"s":{"type":"short","doc_values":false},
        "when":{"type":"date"},"user":{"properties":{"name":{"type":"keyword"},"meta":{"enabled":false}}},
        "geo":{"type":"geo_point"},"en":{"type":"text","analyzer":"french"},"std":{"type":"text","analyzer":"standard"},
        "lower":{"type":"keyword","normalizer":"lowercase"},"d2":{"type":"date","format":"basic_ordinal_date"}}}"#,
    )
    .expect("parses");
    assert_eq!(ty(&m, "title"), Some(FieldType::Text));
    assert_eq!(ty(&m, "title.raw"), Some(FieldType::Keyword));
    assert_eq!(ty(&m, "std"), Some(FieldType::Text));
    assert_eq!(
        ty(&m, "year").map(|t| matches!(
            t,
            FieldType::Int {
                name: "integer",
                ..
            }
        )),
        Some(true)
    );
    assert_eq!(
        ty(&m, "b").map(|t| matches!(
            t,
            FieldType::Int {
                min: -128,
                max: 127,
                ..
            }
        )),
        Some(true)
    );
    assert_eq!(
        ty(&m, "s").map(|t| matches!(t, FieldType::Int { name: "short", .. })),
        Some(true)
    );
    assert_eq!(m.get("s").map(|f| f.doc_values), Some(false));
    assert_eq!(ty(&m, "n"), Some(FieldType::Long));
    assert_eq!(m.get("n").map(|f| f.indexed), Some(false));
    assert_eq!(ty(&m, "when"), Some(FieldType::Date));
    assert_eq!(ty(&m, "user.name"), Some(FieldType::Keyword));
    assert_eq!(ty(&m, "user"), None, "an object is not a field");
    assert_eq!(ty(&m, "geo"), Some(FieldType::GeoPoint));
    assert_eq!(
        ty(&m, "en"),
        Some(FieldType::Unsupported(
            "a [text] field with [analyzer]".into()
        ))
    );
    assert!(matches!(ty(&m, "lower"), Some(FieldType::Unsupported(_))));
    assert!(matches!(ty(&m, "d2"), Some(FieldType::Unsupported(_))));
    assert_eq!(m.len(), 13);
    assert!(!m.is_empty());
}

// docs/specs/extension-analyzer AC-13
#[test]
fn a_pinned_analyzer_keeps_the_field_text_and_names_the_pin() {
    let pins = vec!["ext_a".to_owned()];
    let read = |json: &str| Mapping::from_json_pinned(json, &pins).expect("parses");
    let m = read(r#"{"properties":{"t":{"type":"text","analyzer":"ext_a"}}}"#);
    let f = m.get("t").expect("field");
    assert_eq!(f.ty, FieldType::Text);
    assert_eq!(f.analyzer.as_deref(), Some("ext_a"));
    // The same pin as the search analyzer is the same analysis.
    let same = read(
        r#"{"properties":{"t":{"type":"text","analyzer":"ext_a","search_analyzer":"ext_a"}}}"#,
    );
    assert_eq!(same.get("t").expect("t").analyzer.as_deref(), Some("ext_a"));
    // Another search analyzer, a name the index does not pin, a keyword
    // field and an index with no pins are all unsupported.
    for json in [
        r#"{"properties":{"t":{"type":"text","analyzer":"ext_a","search_analyzer":"standard"}}}"#,
        r#"{"properties":{"t":{"type":"text","analyzer":"ext_b"}}}"#,
        r#"{"properties":{"t":{"type":"keyword","analyzer":"ext_a"}}}"#,
    ] {
        let m = read(json);
        assert!(
            matches!(m.get("t").expect("t").ty, FieldType::Unsupported(_)),
            "{json}"
        );
        assert_eq!(m.get("t").expect("t").analyzer, None);
    }
    let none = Mapping::from_json(r#"{"properties":{"t":{"type":"text","analyzer":"ext_a"}}}"#)
        .expect("parses");
    assert!(matches!(
        none.get("t").expect("t").ty,
        FieldType::Unsupported(_)
    ));
}

#[test]
fn the_escaped_form_and_the_typed_form() {
    let m = Mapping::from_escaped(br#"{\"_doc\":{\"properties\":{\"t\":{\"type\":\"text\"}}}}"#)
        .expect("parses");
    assert_eq!(ty(&m, "t"), Some(FieldType::Text));
    assert!(Mapping::from_json("{}").expect("empty").is_empty());
}

#[test]
fn malformed_mappings_are_refused() {
    assert!(Mapping::from_json("[]").is_err());
    assert!(Mapping::from_json(r#"{"properties":{"a":1}}"#).is_err());
    assert!(Mapping::from_json("{").is_err());
    assert!(Mapping::from_escaped(br#"\q"#).is_err());
    let many: Vec<String> = (0..=MAX_FIELDS)
        .map(|i| format!(r#""f{i}":{{"type":"long"}}"#))
        .collect();
    let json = format!(r#"{{"properties":{{{}}}}}"#, many.join(","));
    assert_eq!(
        Mapping::from_json(&json),
        Err(MappingError(format!("more than [{MAX_FIELDS}] fields")))
    );
    let at_limit = format!(r#"{{"properties":{{{}}}}}"#, many[..MAX_FIELDS].join(","));
    assert_eq!(
        Mapping::from_json(&at_limit).map(|m| m.len()),
        Ok(MAX_FIELDS)
    );
    assert_eq!(MappingError("x".into()).to_string(), "mapping: x");
}

#[test]
fn nested_objects_are_paths_that_hold_their_fields() {
    let m = Mapping::from_json(
        r#"{"properties":{"c":{"type":"nested","properties":{"w":{"type":"keyword"},
        "d":{"type":"nested","properties":{"x":{"type":"long"}}}}},"o":{"properties":{"n":{"type":"nested","properties":{"y":{"type":"long"}}}}}}}"#,
    )
    .expect("parses");
    assert!(m.has_nested());
    assert!(m.is_nested("c") && m.is_nested("c.d") && m.is_nested("o.n"));
    assert!(!m.is_nested("o") && !m.is_nested("c.w"));
    // A nested object is no field; its own fields are, by full name.
    assert_eq!(m.get("c"), None);
    assert_eq!(ty(&m, "c.w"), Some(FieldType::Keyword));
    assert_eq!(ty(&m, "c.d.x"), Some(FieldType::Long));
    assert_eq!(m.nested_parent("c"), None);
    assert_eq!(m.nested_parent("c.d"), Some("c"));
    assert_eq!(m.nested_parent("o.n"), None);
    assert!(
        !Mapping::from_json(r#"{"properties":{"a":{"type":"keyword"}}}"#)
            .expect("parses")
            .has_nested()
    );
}

#[test]
fn what_the_fields_api_reads_of_a_field_is_recorded() {
    let m = Mapping::from_json(
        r#"{"properties":{
          "t":{"type":"text","fields":{"k":{"type":"keyword","ignore_above":8}}},
          "n":{"type":"keyword","null_value":"x"},
          "i":{"type":"integer","ignore_malformed":true},
          "c":{"type":"long","coerce":false},
          "p":{"type":"text","index_prefixes":{}},
          "q":{"type":"text","index_phrases":true},
          "r":{"type":"text","index_phrases":false},
          "a":{"type":"keyword","copy_to":"x"},
          "b":{"type":"keyword","copy_to":["y","z"]}
        }}"#,
    )
    .expect("reads");
    let fetch = |name: &str| m.get(name).expect("a field").fetch.clone();
    assert_eq!(fetch("t").parent, None);
    assert_eq!(fetch("t.k").parent.as_deref(), Some("t"));
    assert_eq!(fetch("t.k").ignore_above, Some(8));
    for (name, option) in [
        ("n", "null_value"),
        ("c", "coerce"),
        ("p", "index_prefixes"),
        ("q", "index_phrases"),
    ] {
        assert_eq!(fetch(name).unserved, Some(option), "{name}");
    }
    assert_eq!(fetch("r").unserved, None);
    assert!(fetch("i").ignore_malformed && fetch("i").unserved.is_none());
    assert!(!fetch("n").ignore_malformed);
    for (name, target) in [
        ("x", true),
        ("y", true),
        ("z", true),
        ("a", false),
        ("t", false),
    ] {
        assert_eq!(m.is_copy_target(name), target, "{name}");
    }
}

#[test]
fn stored_fields_and_objects_are_recorded() {
    let m = Mapping::from_json(
        r#"{"properties":{
          "s":{"type":"keyword","store":true},
          "u":{"type":"keyword","store":false},
          "v":{"type":"keyword"},
          "o":{"properties":{"p":{"type":"keyword"}}},
          "n":{"type":"nested","properties":{"q":{"type":"keyword"}}}
        }}"#,
    )
    .expect("reads");
    assert!(m.get("s").expect("s").fetch.stored);
    assert!(!m.get("u").expect("u").fetch.stored);
    assert!(!m.get("v").expect("v").fetch.stored);
    assert!(m.is_object("o") && m.is_object("n"));
    assert!(!m.is_object("v") && !m.is_object("o.p"));
}

#[test]
fn a_geo_point_that_refuses_a_z_value_is_recorded() {
    let m = Mapping::from_json(
        r#"{"properties":{"a":{"type":"geo_point","ignore_z_value":false},
        "b":{"type":"geo_point","ignore_z_value":true},"c":{"type":"geo_point"}}}"#,
    )
    .expect("reads");
    let strict = |name: &str| m.get(name).expect("a field").fetch.strict_z;
    assert_eq!(
        (strict("a"), strict("b"), strict("c")),
        (true, false, false)
    );
    assert!(m.get("a").expect("a").fetch.unserved.is_none());
}

#[test]
fn a_geo_point_null_value_is_skipped_not_refused() {
    let m = Mapping::from_json(
        r#"{"properties":{"g":{"type":"geo_point","null_value":{"lat":1.0,"lon":2.0}},
        "after":{"type":"keyword"}}}"#,
    )
    .expect("reads");
    assert!(m.get("g").expect("g").fetch.unserved.is_none());
    // The object's members were not read as fields.
    assert!(m.get("lat").is_none() && m.get("after").is_some());
}

#[test]
fn an_option_set_to_its_default_serves_as_if_unset() {
    let m = Mapping::from_json(
        r#"{"properties":{
          "m":{"type":"integer","ignore_malformed":false},
          "c":{"type":"long","coerce":true},
          "zt":{"type":"geo_point","ignore_z_value":true},
          "zf":{"type":"geo_point","ignore_z_value":false},
          "q":{"type":"text","index_phrases":false},
          "k":{"type":"keyword","store":false}
        }}"#,
    )
    .expect("reads");
    let fetch = |name: &str| m.get(name).expect("a field").fetch.clone();
    assert_eq!(fetch("m").unserved, None);
    assert_eq!(fetch("c").unserved, None);
    assert_eq!(fetch("zt").unserved, None);
    // a geo_point that refuses a z value is served, and recorded as strict
    assert_eq!(fetch("zf").unserved, None);
    assert!(fetch("zf").strict_z && !fetch("zt").strict_z);
    assert_eq!(fetch("q").unserved, None);
    assert!(!fetch("k").stored);
}

#[test]
fn a_key_that_is_not_an_object_is_skipped_whole() {
    // `_meta` holds an object that is not `properties`, and `properties`
    // may not be an object at all; neither is read as fields.
    let m = Mapping::from_json(
        r#"{"_meta":{"enabled":false},"properties":{"a":{"type":"keyword","method":"x","index":false}}}"#,
    )
    .expect("parses");
    assert_eq!(m.len(), 1);
    // A `method` that is not an object does not swallow the keys after it.
    assert_eq!(m.get("a").map(|f| f.indexed), Some(false));
    let m =
        Mapping::from_json(r#"{"properties":3,"_meta":{"properties":{"x":1}}}"#).expect("parses");
    assert!(m.is_empty());
}

#[test]
fn an_escaped_mapping_over_the_limit_is_refused_by_name() {
    let big = "a".repeat(MAX_MAPPING_BYTES + 1);
    let said = Mapping::unescape(big.as_bytes()).expect_err("refused").0;
    assert_eq!(said, "larger than its limit");
    let at = "a".repeat(MAX_MAPPING_BYTES);
    assert_eq!(
        Mapping::unescape(at.as_bytes()).map(|s| s.len()),
        Ok(MAX_MAPPING_BYTES)
    );
}

#[test]
fn analyzers_pin_or_mark_a_field_only_when_they_differ_from_standard() {
    let pins = ["french".to_owned()];
    let read = |field: &str| {
        let json = format!(r#"{{"properties":{{"f":{field}}}}}"#);
        Mapping::from_json_pinned(&json, &pins).expect("reads")
    };
    let f = |m: &Mapping| m.get("f").expect("f").clone();
    // pinned, with a search analyzer that is the pin or absent
    for extra in [
        "",
        r#","search_analyzer":"french""#,
        r#","search_quote_analyzer":"french""#,
    ] {
        let m = read(&format!(r#"{{"type":"text","analyzer":"french"{extra}}}"#));
        assert_eq!(f(&m).ty, FieldType::Text, "{extra}");
        assert_eq!(f(&m).analyzer.as_deref(), Some("french"), "{extra}");
    }
    // another search analyzer or quote analyzer leaves the pin: the field is then
    // named by its analyzer, the first option that is not the default
    for extra in [
        r#","search_analyzer":"nope""#,
        r#","search_quote_analyzer":"nope""#,
    ] {
        let m = read(&format!(r#"{{"type":"text","analyzer":"french"{extra}}}"#));
        assert_eq!(
            f(&m).ty,
            FieldType::Unsupported("a [text] field with [analyzer]".into()),
            "{extra}"
        );
        assert_eq!(f(&m).analyzer, None);
    }
    let m = read(r#"{"type":"text","search_quote_analyzer":"standard"}"#);
    assert_eq!(
        f(&m).ty,
        FieldType::Unsupported("a [text] field with [search_quote_analyzer]".into())
    );
    // standard is the default: neither it nor a standard search analyzer is an option
    let m = read(r#"{"type":"text","analyzer":"standard","search_analyzer":"standard"}"#);
    assert_eq!(f(&m).ty, FieldType::Text);
    let m = read(r#"{"type":"text","search_analyzer":"nope"}"#);
    assert_eq!(
        f(&m).ty,
        FieldType::Unsupported("a [text] field with [search_analyzer]".into())
    );
    // an analyzer the index defines or a built-in may differ at search time:
    // `analyzer` stays the index analyzer, the others say how a query is read
    let all = |m: &Mapping| (f(m).analyzer, f(m).search_analyzer, f(m).quote_analyzer);
    let some = |s: &str| Some(s.to_owned());
    let m = read(r#"{"type":"text","analyzer":"french","search_analyzer":"standard"}"#);
    assert_eq!(f(&m).ty, FieldType::Text);
    assert_eq!(all(&m), (some("french"), some("standard"), None));
    assert!(f(&m).diverges());
    let m = read(r#"{"type":"text","analyzer":"standard","search_analyzer":"french"}"#);
    assert_eq!(all(&m), (None, some("french"), None));
    let m = read(r#"{"type":"text","analyzer":"french","search_quote_analyzer":"standard"}"#);
    assert_eq!(all(&m), (some("french"), some("french"), some("standard")));
    let m = read(r#"{"type":"text","analyzer":"french","search_analyzer":"whitespace"}"#);
    assert_eq!(all(&m), (some("french"), some("whitespace"), None));
    let m = read(r#"{"type":"text","analyzer":"french","search_analyzer":"french"}"#);
    assert_eq!(all(&m), (some("french"), None, None));
    assert!(!f(&m).diverges());
    // a pin is only for text
    let m = read(r#"{"type":"keyword","analyzer":"french"}"#);
    assert!(matches!(f(&m).ty, FieldType::Unsupported(_)));
}

#[test]
fn a_scaled_float_needs_a_positive_finite_scaling_factor() {
    let read = |extra: &str| {
        let json = format!(r#"{{"properties":{{"s":{{"type":"scaled_float"{extra}}}}}}}"#);
        Mapping::from_json(&json)
            .expect("reads")
            .get("s")
            .expect("s")
            .ty
            .clone()
    };
    assert_eq!(
        read(r#","scaling_factor":100"#).scaling_factor(),
        Some(100.0)
    );
    assert_eq!(read(r#","scaling_factor":0.5"#).scaling_factor(), Some(0.5));
    for extra in [
        "",
        r#","scaling_factor":0"#,
        r#","scaling_factor":-2"#,
        r#","scaling_factor":"x""#,
        r#","scaling_factor":"Infinity""#,
        r#","scaling_factor":"NaN""#,
    ] {
        assert_eq!(
            read(extra),
            FieldType::Unsupported("a [scaled_float] field".into()),
            "{extra}"
        );
    }
}

#[test]
fn every_type_names_itself_in_a_refusal() {
    let names = [
        (FieldType::Float, "a [float] field"),
        (FieldType::Double, "a [double] field"),
        (FieldType::HalfFloat, "a [half_float] field"),
        (
            FieldType::Scaled(1.0f64.to_bits()),
            "a [scaled_float] field",
        ),
        (FieldType::GeoPoint, "a [geo_point] field"),
        (FieldType::Unsupported("a [x] field".into()), "a [x] field"),
        (FieldType::Text, "a [text] field"),
        (FieldType::Keyword, "a [keyword] field"),
        (
            FieldType::Int {
                name: "short",
                min: 0,
                max: 1,
            },
            "short",
        ),
        (FieldType::Long, "a [long] field"),
        (FieldType::Date, "a [date] field"),
    ];
    for (ty, want) in names {
        assert_eq!(ty.refusal_name(), want);
    }
    assert_eq!(FieldType::Text.scaling_factor(), None);
}

#[test]
fn the_object_paths_stop_being_recorded_at_the_field_limit() {
    let objects = |n: usize| {
        let props: Vec<String> = (0..n)
            .map(|i| format!(r#""o{i}":{{"properties":{{}}}}"#))
            .collect();
        let json = format!(r#"{{"properties":{{{}}}}}"#, props.join(","));
        Mapping::from_json(&json).expect("reads")
    };
    let m = objects(MAX_FIELDS + 1);
    assert!(m.is_object(&format!("o{}", MAX_FIELDS - 1)));
    assert!(!m.is_object(&format!("o{MAX_FIELDS}")));
}

#[test]
fn an_object_typed_explicitly_is_an_object_not_a_field() {
    let m = Mapping::from_json(
        r#"{"properties":{"o":{"type":"object","properties":{"a":{"type":"keyword"}}},"e":{"type":"object"},"off":{"type":"object","enabled":false}}}"#,
    )
    .expect("mapping");
    for name in ["o", "e", "off"] {
        assert!(m.is_object(name), "{name}");
        assert_eq!(ty(&m, name), None, "{name}");
    }
    assert_eq!(ty(&m, "o.a"), Some(FieldType::Keyword));
    // A mapping of objects alone is a mapping, as `documentMapper` is.
    let objects = Mapping::from_json(r#"{"properties":{"e":{"type":"object"}}}"#).expect("m");
    assert!(!objects.is_empty());
    assert!(
        Mapping::from_json(r#"{"properties":{}}"#)
            .expect("m")
            .is_empty()
    );
}
