//! A stored method's omitted engine survives metadata updates and echoes.

use oss_doc::mapping::json::{Json, parse};
use oss_doc::mapping::{Mapping, ParseOptions, Value};

const METHOD: &str = r#"{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"cosinesimil","parameters":{"ef_search":19,"m":4,"encoder":{"name":"flat"}}}}"#;

fn public(text: &str) -> Mapping {
    Mapping::parse_with(text.as_bytes(), ParseOptions::STORED).unwrap()
}

fn method_at<'a>(root: &'a Json, path: &[&str]) -> &'a Json {
    let mut at = root;
    for part in path {
        at = at.get(part).unwrap();
    }
    at.get("method").unwrap()
}

#[test]
fn unrelated_updates_preserve_omission_and_all_parameters_in_each_mapper_position() {
    let cases: [(String, &[&str]); 3] = [
        (
            format!(r#"{{"properties":{{"v":{METHOD}}}}}"#),
            &["properties", "v"],
        ),
        (
            format!(r#"{{"properties":{{"n":{{"properties":{{"v":{METHOD}}}}}}}}}"#),
            &["properties", "n", "properties", "v"],
        ),
        (
            format!(r#"{{"properties":{{"t":{{"type":"text","fields":{{"v":{METHOD}}}}}}}}}"#),
            &["properties", "t", "fields", "v"],
        ),
    ];
    let scalar = public(r#"{"properties":{"other":{"type":"keyword"}}}"#);
    for (raw, path) in cases {
        let stored = Mapping::from_descriptor(Some(&raw)).unwrap();
        let updated = stored.merge(&scalar).unwrap();
        let text = updated.to_json();
        let json = parse(text.as_bytes()).unwrap();
        let method = method_at(&json, path);
        assert!(
            method.get("engine").is_none(),
            "stored omission is not a new label: {text}"
        );
        assert_eq!(
            method.get("space_type"),
            Some(&Json::Str("cosinesimil".into()))
        );
        let parameters = method.get("parameters").unwrap();
        assert_eq!(parameters.get("ef_search"), Some(&Json::Num("19".into())));
        assert_eq!(parameters.get("m"), Some(&Json::Num("4".into())));
        assert_eq!(
            parameters.get("encoder").unwrap().get("name"),
            Some(&Json::Str("flat".into()))
        );
        assert_eq!(Mapping::from_descriptor(Some(&text)).unwrap(), updated);
    }
}

#[test]
fn echoes_keep_stored_origin_and_changed_fixed_methods_still_refuse() {
    let raw = format!(r#"{{"properties":{{"v":{METHOD}}}}}"#);
    let stored = Mapping::from_descriptor(Some(&raw)).unwrap();
    let incoming = stored
        .parse_update(raw.as_bytes(), ParseOptions::STORED)
        .unwrap();
    assert_eq!(stored, incoming, "origin is not a method value");
    let echo = stored.merge(&incoming).unwrap().to_json();
    let json = parse(echo.as_bytes()).unwrap();
    assert!(
        method_at(&json, &["properties", "v"])
            .get("engine")
            .is_none()
    );
    let changed = stored
        .parse_update(
            raw.replace("\"m\":4", "\"m\":8").as_bytes(),
            ParseOptions::STORED,
        )
        .unwrap();
    assert_ne!(
        stored, changed,
        "different immutable methods are different mappings"
    );
    assert!(stored.merge(&changed).is_err());
    let fresh = incoming.to_json();
    let json = parse(fresh.as_bytes()).unwrap();
    assert!(
        method_at(&json, &["properties", "v"])
            .get("engine")
            .is_some(),
        "public parsing cannot acquire stored omission privilege"
    );
}

#[test]
fn explicit_stored_engines_stay_explicit_and_old_binary_fields_keep_metadata() {
    for engine in ["lucene", "faiss"] {
        let raw = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{{"engine":"{engine}","name":"hnsw","parameters":{{"m":4}}}}}}}}}}"#
        );
        let stored = Mapping::from_descriptor(Some(&raw)).unwrap();
        let json = parse(stored.to_json().as_bytes()).unwrap();
        assert_eq!(
            method_at(&json, &["properties", "v"]).get("engine"),
            Some(&Json::Str(engine.into()))
        );
    }
    let raw = format!(
        r#"{{"properties":{{"v":{}}}}}"#,
        METHOD.replace("flat", "binary")
    );
    assert!(Mapping::parse_with(raw.as_bytes(), ParseOptions::STORED).is_err());
    let stored = Mapping::from_descriptor(Some(&raw)).unwrap();
    let scalar = public(r#"{"properties":{"other":{"type":"long"}}}"#);
    let text = stored.merge(&scalar).unwrap().to_json();
    let json = parse(text.as_bytes()).unwrap();
    let method = method_at(&json, &["properties", "v"]);
    assert!(method.get("engine").is_none());
    assert_eq!(
        method
            .get("parameters")
            .unwrap()
            .get("encoder")
            .unwrap()
            .get("name"),
        Some(&Json::Str("binary".into()))
    );
}

#[test]
fn absent_and_null_parameters_keep_valid_json_and_an_explicit_override_is_not_hidden() {
    for method in [r#"{"name":"hnsw"}"#, r#"{"name":"hnsw","parameters":null}"#] {
        let raw = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{method}}}}}}}"#
        );
        let stored = Mapping::from_descriptor(Some(&raw)).unwrap();
        let text = stored.to_json();
        let json = parse(text.as_bytes()).unwrap();
        assert!(
            method_at(&json, &["properties", "v"])
                .get("engine")
                .is_none()
        );
        let leaves = stored.leaves();
        let Some(Value::Method(method)) = leaves[0].1.get("method") else {
            panic!("method")
        };
        let mut explicit = method.clone();
        explicit.engine = Some("faiss".into());
        let mut field = leaves[0].1.clone();
        field.set("method", Value::Method(explicit));
        let mut rendered = String::new();
        field.write_body(&mut rendered);
        assert_eq!(
            parse(rendered.as_bytes())
                .unwrap()
                .get("method")
                .unwrap()
                .get("engine"),
            Some(&Json::Str("faiss".into()))
        );
    }
}
