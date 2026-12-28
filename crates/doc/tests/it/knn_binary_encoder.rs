//! docs/specs/knn-binary-encoder: request refusal and historical descriptors.

use oss_doc::mapping::{DynType, Mapping, ParseOptions};

const LEGACY: &str = r#"{"properties":{"v":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"faiss","parameters":{"encoder":{"name":"binary"}}}}}}"#;

fn on() -> ParseOptions {
    ParseOptions {
        knn: Some(true),
        ..ParseOptions::default()
    }
}

#[test]
fn new_binary_encoders_are_refused_even_with_stored_parse_options() {
    for options in [on(), ParseOptions::STORED] {
        let err = Mapping::parse_with(LEGACY.as_bytes(), options).unwrap_err();
        assert!(err.is_unsupported(), "{err:?}");
        assert!(
            err.reason.contains("binary quantization is not supported"),
            "{err:?}"
        );
        let err = Mapping::parse_pinned(LEGACY.as_bytes(), options).unwrap_err();
        assert!(err.is_unsupported());
    }
    for encoder in [r#""flat""#, r#""binary""#] {
        let mapping = LEGACY.replace(r#""binary""#, encoder);
        let error = Mapping::parse_with(mapping.as_bytes(), on()).unwrap_err();
        assert!(error.is_unsupported());
        assert!(error.reason.contains(if encoder == r#""flat""# {
            "native Faiss graph storage"
        } else {
            "binary quantization is not supported"
        }));
        assert!(Mapping::from_descriptor(Some(&mapping)).is_ok());
    }
    let minimal = br#"{"properties":{"v":{"type":"knn_vector","dimension":2}}}"#;
    assert!(Mapping::parse_with(minimal, on()).is_ok());
}

#[test]
fn historical_descriptors_round_trip_and_allow_unrelated_mapping_updates() {
    for pinned in [false, true] {
        let parse = if pinned {
            Mapping::from_descriptor_pinned
        } else {
            Mapping::from_descriptor
        };
        let stored = parse(Some(LEGACY)).expect("historical binary label loads");
        let text = stored.to_json();
        assert!(text.contains(r#""encoder":{"name":"binary","parameters":{}}"#));
        assert_eq!(parse(Some(&text)).unwrap(), stored);
        let update = Mapping::parse(br#"{"properties":{"tag":{"type":"keyword"}}}"#).unwrap();
        let merged = stored.merge(&update).unwrap();
        assert!(merged.to_json().contains(r#""name":"binary""#));
        assert!(merged.leaves().iter().any(|(name, _)| name == "tag"));
    }
}

#[test]
fn binary_dynamic_templates_cannot_create_unquantized_fields() {
    let text = r#"{"dynamic_templates":[{"vectors":{"match":"v*","mapping":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"faiss","parameters":{"encoder":{"name":"binary"}}}}}}]}"#;
    let err = Mapping::parse_with(text.as_bytes(), on()).unwrap_err();
    assert!(err.is_unsupported());
    // Historical templates load, but materializing an unwritten binary
    // field must not silently create another unquantized graph.
    let stored = Mapping::from_descriptor(Some(text)).unwrap();
    let err = stored.templates()[0]
        .build("v1", DynType::Double)
        .unwrap_err();
    assert!(err.is_unsupported());
    let placeholder = text.replace("knn_vector", "{name}");
    assert!(
        Mapping::parse_with(placeholder.as_bytes(), on())
            .unwrap_err()
            .is_unsupported()
    );
    let plain = text.replace("binary", "flat");
    let error = Mapping::parse_with(plain.as_bytes(), on()).unwrap_err();
    assert!(error.reason.contains("native Faiss graph storage"));
    let legacy = Mapping::from_descriptor(Some(&plain)).unwrap();
    assert!(legacy.templates()[0].build("v1", DynType::Double).is_ok());
    let multi = r#"{"dynamic_templates":[{"numbers":{"match":"v*","mapping":{"type":"long","fields":{"v":{"type":"knn_vector","dimension":1,"method":{"name":"hnsw","engine":"faiss","parameters":{"encoder":{"name":"binary"}}}}}}}}]}"#;
    let err = Mapping::parse_with(multi.as_bytes(), on()).unwrap_err();
    assert!(err.is_unsupported(), "{multi}: {err:?}");
    let stored = Mapping::from_descriptor(Some(multi)).expect("old multi-field template");
    assert!(
        stored.templates()[0]
            .build("v1", DynType::Long)
            .unwrap_err()
            .is_unsupported()
    );
    let err = oss_doc::document::parse(&stored, "1", br#"{"v1":1}"#).unwrap_err();
    let err = err
        .caused_by
        .expect("document parse wraps the unsupported mapping");
    assert!(
        err.reason.contains("binary quantization is not supported"),
        "{err:?}"
    );
}
