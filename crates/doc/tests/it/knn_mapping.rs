//! docs/specs/knn-vector-mapping: what the recorded fixtures do not pin: the
//! shapes a caller that does not index `knn_vector` or does not index the
//! field's shape is told are unsupported, never invalid.

use oss_doc::mapping::{Mapping, MappingError, ParseOptions};

const ON: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: Some(true),
    knn_models: false,
    nested: false,
    geo: false,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn field(extra: &str) -> String {
    format!(r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3{extra}}}}}}}"#)
}

const HNSW: &str = r#","method":{"name":"hnsw","engine":"lucene"}"#;

fn unsupported(text: &str) -> bool {
    matches!(Mapping::parse_with(text.as_bytes(), ON), Err(e) if e.is_unsupported())
}

#[test]
fn a_caller_that_does_not_ask_for_knn_vector_is_told_it_is_unsupported() {
    let text = field(HNSW);
    let e: MappingError = Mapping::parse(text.as_bytes()).unwrap_err();
    assert!(e.is_unsupported(), "{e:?}");
    assert!(Mapping::parse_with(text.as_bytes(), ON).is_ok());
}

// docs/specs/knn-half-float AC-1: a half-float field is a mapping this writer indexes.
#[test]
fn a_half_float_field_is_accepted() {
    for extra in [
        r#","data_type":"half_float""#,
        r#","data_type":"half_float","method":{"name":"hnsw","engine":"lucene"}"#,
    ] {
        let text = field(extra);
        assert!(Mapping::parse_with(text.as_bytes(), ON).is_ok(), "{extra}");
    }
}

#[test]
fn the_shapes_this_writer_does_not_index_are_unsupported_not_invalid() {
    for extra in [
        r#","method":{"name":"hnsw","engine":null}"#,
        r#","store":true,"method":{"name":"hnsw","engine":"lucene"}"#,
        r#","doc_values":true,"method":{"name":"hnsw","engine":"lucene"}"#,
        // The shapes the stock recording does not show with a mode or a level.
        r#","mode":"on_disk","data_type":"half_float""#,
        r#","mode":"on_disk","method":{"name":"hnsw","engine":"faiss","parameters":{"encoder":{"name":"flat"}}}"#,
        r#","engine":"lucene","method":{"name":"hnsw","engine":"lucene"}"#,
    ] {
        assert!(unsupported(&field(extra)), "{extra}");
    }
}

// docs/specs/knn-plugin-api AC-31: the refusals recorded from the stock plugin.
#[test]
fn a_model_takes_neither_a_method_nor_a_dimension() {
    let reason = |text: &str| Mapping::parse_with(text.as_bytes(), ON).unwrap_err().reason;
    // The method is checked first: the recording names both.
    assert_eq!(
        reason(&field(
            r#","model_id":"m","method":{"name":"hnsw","engine":"faiss"}"#
        )),
        "Failed to parse mapping [_doc]: Method and model can not be both specified in the mapping: v"
    );
    assert_eq!(
        reason(&field(r#","model_id":"m""#)),
        "Failed to parse mapping [_doc]: Cannot specify both a modelId and dimension in the mapping: v"
    );
    // A model alone is valid, and not indexed here yet.
    let alone = r#"{"properties":{"v":{"type":"knn_vector","model_id":"m"}}}"#;
    assert!(unsupported(alone));
}

#[test]
fn a_field_with_a_method_on_an_index_without_knn_is_refused() {
    let off = ParseOptions {
        knn: Some(false),
        ..ParseOptions::default()
    };
    let e = Mapping::parse_with(field(HNSW).as_bytes(), off).unwrap_err();
    assert!(!e.is_unsupported());
    assert_eq!(
        e.reason,
        "Failed to parse mapping [_doc]: Cannot set modelId or method parameters when index.knn setting is false"
    );
}

#[test]
fn an_index_without_knn_keeps_an_exact_only_vector_in_its_mapping() {
    let off = ParseOptions {
        knn: Some(false),
        ..ON
    };
    let mapping = Mapping::parse_with(field("").as_bytes(), off).unwrap();
    let stored = mapping.to_json();
    assert_eq!(
        stored,
        r#"{"properties":{"v":{"type":"knn_vector","doc_values":true,"dimension":3}}}"#
    );
    assert_eq!(Mapping::from_descriptor(Some(&stored)).unwrap(), mapping);
}

#[test]
fn echoing_a_legacy_graph_mapping_on_a_disabled_index_keeps_its_storage() {
    let off = ParseOptions {
        knn: Some(false),
        ..ON
    };
    for extra in ["", HNSW] {
        let legacy = field(extra);
        let old = Mapping::from_descriptor(Some(&legacy)).unwrap();
        let echo = old.to_json();
        let parsed = old.parse_update(echo.as_bytes(), off).unwrap();
        assert_eq!(old.merge(&parsed).unwrap().to_json(), echo);

        let new =
            br#"{"properties":{"new":{"type":"knn_vector","dimension":3,"doc_values":false}}}"#;
        let parsed = old.parse_update(new, off).unwrap();
        let written = old.merge(&parsed).unwrap().to_json();
        assert!(written.contains(r#""new":{"type":"knn_vector","doc_values":true,"dimension":3}"#));
        assert!(!written.contains(r#""v":{"type":"knn_vector","doc_values":true"#));
    }
}

#[test]
fn the_method_is_written_with_its_resolved_space_and_reads_back() {
    let text = field(
        r#","method":{"name":"hnsw","engine":"LUCENE","parameters":{"m":8,"ef_construction":64}}"#,
    );
    let mapping = Mapping::parse_with(text.as_bytes(), ON).unwrap();
    let written = mapping.to_json();
    assert_eq!(
        written,
        r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"lucene","space_type":"l2","name":"hnsw","parameters":{"ef_construction":64,"m":8}}}}}"#
    );
    assert_eq!(
        Mapping::parse_with(written.as_bytes(), ON).unwrap(),
        mapping
    );
}

#[test]
fn the_order_of_the_method_parameters_is_not_part_of_the_mapping() {
    let a = field(
        r#","method":{"name":"hnsw","engine":"lucene","parameters":{"m":8,"ef_construction":64}}"#,
    );
    let b = field(
        r#","method":{"name":"hnsw","engine":"lucene","parameters":{"ef_construction":64,"m":8}}"#,
    );
    assert_eq!(
        Mapping::parse_with(a.as_bytes(), ON).unwrap(),
        Mapping::parse_with(b.as_bytes(), ON).unwrap()
    );
}

#[test]
fn a_method_that_can_be_neither_unsupported_nor_valid_is_refused_in_the_plugins_order() {
    // The space type conflict is found before the engine's own checks.
    let text = field(
        r#","space_type":"l2","method":{"name":"bogus","engine":"lucene","space_type":"cosinesimil"}"#,
    );
    let e = Mapping::parse_with(text.as_bytes(), ON).unwrap_err();
    assert!(
        e.reason
            .ends_with(r#"Cannot specify conflicting space types: "[cosinesimil]" "[l2]""#),
        "{e:?}"
    );
}

#[test]
fn each_unsupported_shape_says_which_it_is() {
    let reason = |extra: &str| {
        Mapping::parse_with(field(extra).as_bytes(), ON)
            .unwrap_err()
            .reason
    };
    assert_eq!(
        reason(r#","method":{"name":"flat"}"#),
        "knn_vector flat method"
    );
    assert_eq!(
        reason(r#","mode":"on_disk","data_type":"half_float""#),
        "[mode] or [compression_level] with this vector shape on field [v]"
    );
    assert_eq!(
        reason(r#","method":{"name":"hnsw","engine":"lucene","parameters":{"m":null}}"#),
        "knn_vector null method parameter"
    );
}

#[test]
fn a_method_parameter_must_be_an_integer_that_fits() {
    let reason = |param: &str| {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{{"name":"hnsw","engine":"lucene","parameters":{{"m":{param}}}}}}}}}}}"#
        );
        Mapping::parse_with(text.as_bytes(), ON).unwrap_err().reason
    };
    let reason = |param: &str| reason(param).replace("Failed to parse mapping [_doc]: ", "");
    let not_integer =
        "Validation Failed: 1: value is not an instance of Integer for Integer parameter [m].;";
    assert_eq!(reason("3000000000"), not_integer);
    assert_eq!(reason("1.5"), not_integer);
    assert_eq!(
        reason("0"),
        "Validation Failed: 1: parameter validation failed for Integer parameter [m].;"
    );
}

#[test]
fn a_method_without_a_dimension_is_told_the_dimension_is_missing() {
    let text =
        r#"{"properties":{"v":{"type":"knn_vector","method":{"name":"hnsw","engine":"lucene"}}}}"#;
    let e = Mapping::parse_with(text.as_bytes(), ON).unwrap_err();
    assert_eq!(
        e.reason,
        "Failed to parse mapping [_doc]: Dimension value missing for vector: v"
    );
}

#[test]
fn a_stored_mapping_with_a_vector_field_is_read_whatever_the_setting() {
    let text = r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}"#;
    assert!(Mapping::parse(text.as_bytes()).is_err());
    assert!(Mapping::from_descriptor(Some(text)).is_ok());
}

#[test]
fn methodless_mappings_remain_accepted_and_new_implicit_faiss_methods_refuse() {
    for extra in ["", r#","space_type":"innerproduct""#] {
        let mapping = Mapping::parse_with(field(extra).as_bytes(), ON);
        assert!(mapping.is_ok(), "{extra}: {:?}", mapping.err());
    }
    let implicit = field(r#","method":{"name":"hnsw"}"#);
    let error = Mapping::parse_with(implicit.as_bytes(), ON).unwrap_err();
    assert!(error.is_unsupported());
    assert!(error.reason.contains("native Faiss graph storage"));
    let legacy = Mapping::from_descriptor(Some(&implicit)).unwrap();
    assert!(!legacy.to_json().contains("engine"));
    // The default still meets the plugin's checks.
    let reason = |extra: &str| {
        Mapping::parse_with(field(extra).as_bytes(), ON)
            .unwrap_err()
            .reason
    };
    assert!(reason(r#","space_type":"hamming""#).contains("hamming"));
}

#[test]
fn updating_a_nested_legacy_graph_refuses_storage_changes_but_allows_an_exact_sibling() {
    let off = ParseOptions {
        knn: Some(false),
        nested: true,
        ..ON
    };
    let old = Mapping::from_descriptor(Some(
        r#"{"properties":{"item":{"type":"nested","properties":{"v":{"type":"knn_vector","dimension":3}}}}}"#,
    ))
    .expect("legacy nested graph");
    let conflict = br#"{"properties":{"item":{"type":"nested","properties":{"v":{"type":"knn_vector","dimension":3,"doc_values":true}}}}}"#;
    let error = old.parse_update(conflict, off).expect_err("storage change");
    assert!(error.reason.contains("Cannot change vector storage"));
    let sibling = br#"{"properties":{"item":{"type":"nested","properties":{"exact":{"type":"knn_vector","dimension":3}}}}}"#;
    let update = old.parse_update(sibling, off).expect("exact sibling");
    let written = old.merge(&update).expect("both fields").to_json();
    assert!(written.contains(r#""exact":{"type":"knn_vector","doc_values":true,"dimension":3}"#));
    assert!(written.contains(r#""v":{"type":"knn_vector","dimension":3}"#));

    // Byte and binary vectors are exact-only too, their bytes as they are.
    for data_type in ["byte", "binary"] {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":8,"data_type":"{data_type}"}}}}}}"#
        );
        let written = Mapping::parse_with(text.as_bytes(), off)
            .expect(data_type)
            .to_json();
        assert!(written.contains(r#""doc_values":true"#), "{written}");
    }
}

// docs/specs/knn-binary-vectors AC-1, AC-2: the refusals recorded from the stock plugin.
#[test]
fn a_binary_field_takes_hamming_and_a_dimension_of_whole_bytes() {
    let binary = |dim: u32, extra: &str| {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dim},"data_type":"binary"{extra}}}}}}}"#
        );
        Mapping::parse_with(text.as_bytes(), ON)
    };
    assert!(binary(16, "").is_ok());
    assert!(
        binary(
            16,
            r#","method":{"name":"hnsw","engine":"lucene","space_type":"hamming"}"#
        )
        .is_ok()
    );
    assert!(binary(16, r#","method":{"name":"hnsw","engine":"faiss","space_type":"hamming","parameters":{"m":8}}"#).is_ok());
    let reason = |r: Result<Mapping, oss_doc::mapping::MappingError>| r.unwrap_err().reason;
    assert!(reason(binary(12, "")).ends_with(
        "Validation Failed: 1: Dimension should be multiply of 8 for binary vector data type;"
    ));
    assert!(
        reason(binary(16, r#","space_type":"l2""#))
            .ends_with("Space type [l2] is not supported with [binary] data type")
    );
    assert!(reason(binary(16, r#","method":{"name":"ivf","engine":"faiss"}"#)).contains("ivf"));
    assert!(binary(16, r#","method":{"name":"hnsw","engine":"nmslib"}"#).is_err());
    assert!(binary(16, r#","method":{"name":"hnsw","parameters":{"foo":1}}"#).is_err());
}

// docs/specs/knn-plugin-api AC-39: the recording's accepted and refused values.
#[test]
fn mode_and_compression_level_are_validated_and_kept_as_written() {
    for extra in [
        r#","mode":"on_disk""#,
        r#","mode":"in_memory""#,
        r#","compression_level":"""#,
        r#","compression_level":"1x""#,
        r#","compression_level":"32x","mode":"on_disk""#,
        r#","mode":"on_disk","method":{"name":"hnsw","engine":"lucene"}"#,
        r#","compression_level":"16x","space_type":"innerproduct""#,
    ] {
        let mapping = Mapping::parse_with(field(extra).as_bytes(), ON).expect(extra);
        let out = mapping.to_json();
        for key in ["mode", "compression_level"] {
            if extra.contains(&format!("\"{key}\"")) {
                assert!(out.contains(&format!("\"{key}\":")), "{extra}: {out}");
            }
        }
    }
    let error = |extra: &str| Mapping::parse_with(field(extra).as_bytes(), ON).unwrap_err();
    assert_eq!(
        error(r#","compression_level":"3x""#).reason,
        "Failed to parse mapping [_doc]: Unknown value [3x] for field [compression_level] - accepted values are [, 1x, 2x, 4x, 8x, 16x, 32x]"
    );
    assert_eq!(
        error(r#","mode":"bogus""#).reason,
        "Failed to parse mapping [_doc]: Unknown value [bogus] for field [mode] - accepted values are [null, in_memory, on_disk]"
    );
    assert_eq!(
        error(r#","mode":"on_disk","data_type":"byte""#).reason,
        "Failed to parse mapping [_doc]: Mode cannot be used for non-float data type for field v"
    );
}

#[test]
fn a_stock_mapping_reads_a_vector_field_as_its_index_knn_setting_writes_it() {
    let text = field("");
    let exact = Mapping::from_stock(Some(&text), false).expect("exact-only");
    let graph = Mapping::from_stock(Some(&text), true).expect("graph");
    let leaf = |m: &Mapping| {
        m.leaves()
            .into_iter()
            .find(|(n, _)| n == "v")
            .expect("v")
            .1
            .clone()
    };
    assert!(
        leaf(&exact).uses_exact_knn_values(false),
        "binary doc values"
    );
    assert!(!leaf(&graph).uses_exact_knn_values(false), "a graph field");
    // Java refuses a method where `index.knn` is off; a stored one fails to read.
    let method = field(r#","method":{"name":"hnsw","engine":"lucene"}"#);
    assert!(Mapping::from_stock(Some(&method), false).is_err());
    assert!(Mapping::from_stock(Some(&method), true).is_ok());
    assert_eq!(
        Mapping::from_stock(None, false)
            .expect("none")
            .field_count(),
        0
    );
}
