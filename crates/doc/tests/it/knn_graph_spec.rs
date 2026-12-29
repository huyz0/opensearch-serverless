//! docs/specs/knn-default-method AC-3: what a `knn_vector` field's graph is
//! built with: the method's space, `m` and `ef_construction`, or the default
//! method's, taking the field's own `space_type`.

use lucene_codecs::field_infos::{DocValuesType, FieldInfo, VectorSimilarityFunction};
use lucene_codecs::per_field_knn_vectors::KnnVectorsFormat;
use lucene_codecs::stored_fields::FieldValue;
use oss_doc::document;
use oss_doc::lucene::{FieldNumbers, Indexer, Meta};
use oss_doc::mapping::{Mapping, ParseOptions};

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

#[derive(Default)]
struct Numbers {
    infos: Vec<FieldInfo>,
    graphs: Vec<(i32, i32)>,
    formats: Vec<KnnVectorsFormat>,
}

impl FieldNumbers for Numbers {
    fn number(&mut self, mut info: FieldInfo) -> Result<i32, String> {
        let number = i32::try_from(self.infos.len()).unwrap();
        info.number = number;
        self.infos.push(info);
        Ok(number)
    }

    fn vector_graph(&mut self, _name: &str, m: i32, beam_width: i32) {
        self.graphs.push((m, beam_width));
    }

    fn vector_format(&mut self, name: &str, format: KnnVectorsFormat) {
        assert_eq!(name, "v");
        self.formats.push(format);
    }
}

/// The field's similarity and graph parameters once a document is indexed.
fn built(extra: &str) -> (VectorSimilarityFunction, (i32, i32)) {
    let text = format!(r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2{extra}}}}}}}"#);
    let mapping = Mapping::parse_with(text.as_bytes(), ON).unwrap();
    let source = r#"{"v":[1,2]}"#;
    let parsed = document::parse(&mapping, "1", source.as_bytes()).unwrap();
    let meta = Meta {
        id: "1",
        seq_no: 0,
        primary_term: 1,
        version: 1,
        source: source.as_bytes(),
    };
    let mut numbers = Numbers::default();
    Indexer::new()
        .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
        .unwrap();
    let info = numbers.infos.iter().find(|i| i.name == "v").unwrap();
    (info.vector_similarity_function, numbers.graphs[0])
}

// AC-3
#[test]
fn a_method_gives_the_graph_its_space_and_parameters() {
    let method = r#","method":{"name":"hnsw","engine":"lucene","space_type":"innerproduct","parameters":{"m":8,"ef_construction":50}}"#;
    assert_eq!(
        built(method),
        (VectorSimilarityFunction::MaximumInnerProduct, (8, 50))
    );
}

// AC-3
#[test]
fn no_method_is_the_default_graph_in_the_fields_own_space() {
    assert_eq!(built(""), (VectorSimilarityFunction::Euclidean, (16, 100)));
    assert_eq!(
        built(r#","space_type":"innerproduct""#),
        (VectorSimilarityFunction::MaximumInnerProduct, (16, 100))
    );
    assert_eq!(
        built(r#","space_type":"cosinesimil""#),
        (VectorSimilarityFunction::Cosine, (16, 100))
    );
}

#[test]
fn explicit_native_methods_select_their_codec_after_mapping_round_trip() {
    for (method, format) in [
        ("ivf", KnnVectorsFormat::ivf(128, 0).unwrap()),
        (
            "disk_hnsw",
            KnnVectorsFormat::hnsw_disk(2, 16, 100).unwrap(),
        ),
    ] {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"data_type":"float","method":{{"name":"{method}","engine":"extended"}}}}}}}}"#
        );
        let mapping = Mapping::parse_with(text.as_bytes(), ON).unwrap();
        let echoed = mapping.to_json();
        assert!(echoed.contains(method));
        let mapping = Mapping::parse_with(echoed.as_bytes(), ON).unwrap();
        let source = br#"{"v":[1,2]}"#;
        let parsed = document::parse(&mapping, "1", source).unwrap();
        let meta = Meta {
            id: "1",
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source,
        };
        let mut numbers = Numbers::default();
        Indexer::new()
            .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
            .unwrap();
        assert_eq!(numbers.formats, [format]);
        assert!(numbers.graphs.is_empty());
    }
}

/// docs/specs/native-ann AC-12: the disk HNSW code quantizer is `nibble`
/// unless the mapping says `bbq`; the choice survives the mapping's echo.
#[test]
fn disk_hnsw_quantizer_is_a_mapping_parameter() {
    for (params, wire) in [
        ("", 2),
        (r#","parameters":{"quantizer":"nibble"}"#, 2),
        (r#","parameters":{"quantizer":"bbq"}"#, 0),
        (r#","parameters":{"quantizer":"int7"}"#, 3),
    ] {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"method":{{"name":"disk_hnsw","engine":"extended"{params}}}}}}}}}"#
        );
        let mapping = Mapping::parse_with(text.as_bytes(), ON).unwrap();
        let echoed = mapping.to_json();
        let mapping = Mapping::parse_with(echoed.as_bytes(), ON).unwrap();
        let source = br#"{"v":[1,2]}"#;
        let parsed = document::parse(&mapping, "1", source).unwrap();
        let meta = Meta {
            id: "1",
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source,
        };
        let mut numbers = Numbers::default();
        Indexer::new()
            .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
            .unwrap();
        assert_eq!(
            numbers.formats,
            [KnnVectorsFormat::hnsw_disk(wire, 16, 100).unwrap()]
        );
    }
    for extra in [
        r#"{"name":"disk_hnsw","engine":"extended","parameters":{"quantizer":"int8"}}"#,
        r#"{"name":"disk_hnsw","engine":"extended","parameters":{"quantizer":2}}"#,
        r#"{"name":"disk_hnsw","engine":"extended","parameters":{"quantizer":"bbq","m":8}}"#,
        r#"{"name":"ivf","engine":"extended","parameters":{"quantizer":"nibble"}}"#,
        r#"{"name":"ivf","engine":"extended","parameters":{"quantizer":"int7"}}"#,
        r#"{"name":"ivf","engine":"extended","parameters":{"quantizer":4}}"#,
        r#"{"name":"ivf","engine":"extended","parameters":{"quantizer":"erq9"}}"#,
        r#"{"name":"ivf","engine":"extended","parameters":{"quantizer":"bbq","nlist":8}}"#,
    ] {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"method":{extra}}}}}}}"#
        );
        assert!(Mapping::parse_with(text.as_bytes(), ON).is_err(), "{text}");
    }
}

/// docs/specs/ivf-quantizer AC-2, AC-3: an `ivf` field's code quantizer is
/// `bbq` (wire 0) unless the mapping names another; the choice survives the
/// mapping's echo, and a mapping that names none is unchanged.
#[test]
fn ivf_quantizer_is_a_mapping_parameter() {
    for (params, wire) in [
        ("", 0),
        (r#","parameters":{"quantizer":"bbq"}"#, 0),
        (r#","parameters":{"quantizer":"osq4"}"#, 2),
        (r#","parameters":{"quantizer":"erq2"}"#, 4),
        (r#","parameters":{"quantizer":"erq3"}"#, 5),
        (r#","parameters":{"quantizer":"erq4"}"#, 6),
        (r#","parameters":{"quantizer":"auto"}"#, 12),
    ] {
        let text = format!(
            r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"method":{{"name":"ivf","engine":"extended"{params}}}}}}}}}"#
        );
        let mapping = Mapping::parse_with(text.as_bytes(), ON).unwrap();
        let echoed = mapping.to_json();
        assert_eq!(
            echoed.contains("\"quantizer\""),
            !params.is_empty(),
            "{echoed}"
        );
        let mapping = Mapping::parse_with(echoed.as_bytes(), ON).unwrap();
        let source = br#"{"v":[1,2]}"#;
        let parsed = document::parse(&mapping, "1", source).unwrap();
        let meta = Meta {
            id: "1",
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source,
        };
        let mut numbers = Numbers::default();
        Indexer::new()
            .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
            .unwrap();
        assert_eq!(
            numbers.formats,
            [KnnVectorsFormat::ivf_quantized(128, 0, wire).unwrap()],
            "{params}"
        );
    }
}

#[test]
fn native_methods_refuse_other_encodings_metrics_and_parameters() {
    for extra in [
        r#""method":{"name":"ivf","engine":"extended"},"data_type":"byte""#,
        r#""method":{"name":"ivf","engine":"extended","space_type":"l1"}"#,
        r#""method":{"name":"ivf","engine":"extended","parameters":{"nlist":12}}"#,
        r#""method":{"name":"hnsw","engine":"extended"}"#,
    ] {
        let text =
            format!(r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":2,{extra}}}}}}}"#);
        assert!(Mapping::parse_with(text.as_bytes(), ON).is_err(), "{text}");
    }
}

#[test]
fn the_first_native_field_requires_index_creation() {
    let plain = Mapping::parse_with(br#"{"properties":{"a":{"type":"long"}}}"#, ON).unwrap();
    let native = br#"{"properties":{"a":{"type":"long"},"v":{"type":"knn_vector","dimension":2,"method":{"name":"ivf","engine":"extended"}}}}"#;
    let error = plain.parse_update(native, ON).unwrap_err();
    assert_eq!(error.ty, "illegal_argument_exception");
    assert!(error.reason.contains("at index creation"), "{error:?}");

    let initial = Mapping::parse_with(native, ON).unwrap();
    let stored = Mapping::from_descriptor(Some(&initial.to_json())).unwrap();
    let additional = br#"{"properties":{"other":{"type":"object","properties":{"v":{"type":"knn_vector","dimension":2,"method":{"name":"disk_hnsw","engine":"extended"}}}}}}"#;
    assert!(stored.parse_update(additional, ON).is_ok());

    let stock = br#"{"properties":{"v":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene"}}}}"#;
    assert!(plain.parse_update(stock, ON).is_ok());
}

#[test]
fn dynamic_templates_cannot_introduce_native_formats() {
    let native = br#"{"dynamic_templates":[{"ann":{"match":"v*","mapping":{"type":"knn_vector","dimension":2,"method":{"name":"ivf","engine":"extended"}}}}]}"#;
    let nested = br#"{"dynamic_templates":[{"ann":{"path_match":"objects.*","mapping":{"type":"object","properties":{"v":{"type":"knn_vector","dimension":2,"method":{"name":"disk_hnsw","engine":"{name}"}}}}}}]}"#;
    let plain = Mapping::parse_with(b"{}", ON).unwrap();
    for body in [native.as_slice(), nested.as_slice()] {
        for result in [Mapping::parse_with(body, ON), plain.parse_update(body, ON)] {
            let error = result.unwrap_err();
            assert_eq!(error.ty, "illegal_argument_exception");
            assert!(
                error.reason.contains("outside dynamic templates"),
                "{error:?}"
            );
        }
    }

    let stock = br#"{"dynamic_templates":[{"ann":{"match":"v*","mapping":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene"}}}}]}"#;
    assert!(Mapping::parse_with(stock, ON).is_ok());
    assert!(plain.parse_update(stock, ON).is_ok());
}

#[test]
fn a_stored_dynamic_template_cannot_materialize_a_native_field() {
    let raw = r#"{"dynamic_templates":[{"ann":{"mapping":{"type":"knn_vector","dimension":1,"method":{"name":"ivf","engine":"extended"}}}}]}"#;
    let stored = Mapping::from_descriptor(Some(raw)).unwrap();
    let error = stored.templates()[0]
        .build("v", oss_doc::mapping::DynType::Long)
        .unwrap_err();
    assert!(
        error.reason.contains("outside dynamic templates"),
        "{error:?}"
    );
}

/// The binary doc value an exact-only field of `field` gets for `source`.
fn exact_bytes(field: &str, source: &[u8]) -> (FieldInfo, Option<FieldValue>, bool) {
    let mapping = Mapping::parse_with(
        format!(r#"{{"properties":{{"v":{{"type":"knn_vector",{field}}}}}}}"#).as_bytes(),
        ParseOptions {
            knn: Some(false),
            ..ON
        },
    )
    .unwrap();
    let parsed = document::parse(&mapping, "1", source).unwrap();
    let meta = Meta {
        id: "1",
        seq_no: 0,
        primary_term: 1,
        version: 1,
        source,
    };
    let mut numbers = Numbers::default();
    let (doc, vectors) = Indexer::new()
        .with_exact_knn()
        .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
        .unwrap();
    let info = numbers
        .infos
        .iter()
        .find(|info| info.name == "v")
        .unwrap()
        .clone();
    let bytes = doc
        .fields
        .doc_values
        .iter()
        .find(|value| value.field_number == info.number)
        .map(|value| value.value.clone());
    (info, bytes, numbers.graphs.is_empty() && vectors.is_empty())
}

#[test]
fn an_exact_only_vector_is_a_binary_doc_value_without_a_graph() {
    let (info, bytes, no_graph) = exact_bytes(r#""dimension":2"#, br#"{"v":[1,-2.5]}"#);
    assert_eq!(info.doc_values_type, DocValuesType::Binary);
    assert_eq!(info.vector_dimension, 0);
    assert!(no_graph);
    assert_eq!(
        bytes,
        Some(FieldValue::Binary(vec![0x3f, 0x80, 0, 0, 0xc0, 0x20, 0, 0]))
    );
}

// docs/specs/stock-index-schema AC-8: as the k-NN plugin's `VectorField`
// serializes each data type.
#[test]
fn an_exact_only_vector_is_written_as_its_data_type_serializes() {
    let binary = |field: &str, source: &[u8]| exact_bytes(field, source).1;
    // `Float.floatToFloat16`, low byte first.
    assert_eq!(
        binary(
            r#""dimension":2,"data_type":"half_float""#,
            br#"{"v":[1,-2.5]}"#
        ),
        Some(FieldValue::Binary(vec![0x00, 0x3c, 0x00, 0xc1]))
    );
    // Rounded to the nearest half, a subnormal one too, and a zero below it:
    // 0x2e66, 0x0002, 0x0000 as Java gives them.
    assert_eq!(
        binary(
            r#""dimension":3,"data_type":"half_float""#,
            br#"{"v":[0.1,1e-7,2.98023224e-8]}"#
        ),
        Some(FieldValue::Binary(vec![0x66, 0x2e, 0x02, 0x00, 0x00, 0x00]))
    );
    // Bytes as they are, signed.
    assert_eq!(
        binary(r#""dimension":2,"data_type":"byte""#, br#"{"v":[1,-2]}"#),
        Some(FieldValue::Binary(vec![0x01, 0xfe]))
    );
    // Eight bits a component.
    assert_eq!(
        binary(r#""dimension":16,"data_type":"binary""#, br#"{"v":[5,-1]}"#),
        Some(FieldValue::Binary(vec![0x05, 0xff]))
    );
}

#[test]
fn native_multi_fields_cannot_bypass_writer_admission() {
    let raw = br#"{"properties":{"n":{"type":"long","fields":{"v":{"type":"knn_vector","dimension":1,"method":{"name":"ivf","engine":"extended"}}}}}}"#;
    let plain = Mapping::parse_with(b"{}", ON).unwrap();
    for result in [Mapping::parse_with(raw, ON), plain.parse_update(raw, ON)] {
        let error = result.unwrap_err();
        assert!(error.reason.contains("outside multi-fields"), "{error:?}");
    }
}

#[test]
fn graph_fields_previously_added_to_a_disabled_index_keep_their_format() {
    let mapping = Mapping::from_descriptor(Some(
        r#"{"properties":{
            "new":{"type":"knn_vector","dimension":2,"doc_values":true},
            "legacy":{"type":"knn_vector","dimension":2},
            "explicit":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene"}}
        }}"#,
    ))
    .unwrap();
    let source = br#"{"new":[1,2],"legacy":[2,3],"explicit":[3,4]}"#;
    let parsed = document::parse(&mapping, "1", source).unwrap();
    let meta = Meta {
        id: "1",
        seq_no: 0,
        primary_term: 1,
        version: 1,
        source,
    };
    let mut numbers = Numbers::default();
    let (doc, vectors) = Indexer::new()
        .with_derived_source(true)
        .with_exact_knn()
        .document_with_vectors(&mut numbers, &mapping, &parsed, &meta, None)
        .unwrap();
    assert_eq!(vectors.len(), 2);
    assert_eq!(numbers.graphs.len(), 2);
    for name in ["legacy", "explicit"] {
        let info = numbers.infos.iter().find(|info| info.name == name).unwrap();
        assert_eq!(info.vector_dimension, 2);
        assert_eq!(info.doc_values_type, DocValuesType::None);
    }
    let field = numbers
        .infos
        .iter()
        .find(|info| info.name == "new")
        .unwrap();
    assert_eq!(field.doc_values_type, DocValuesType::Binary);
    let source_info = numbers
        .infos
        .iter()
        .find(|info| info.name == "_source")
        .unwrap();
    let actual = doc
        .stored
        .iter()
        .find(|value| value.field_number == source_info.number)
        .unwrap();
    assert_eq!(
        actual.value,
        FieldValue::Binary(br#"{"new":[1,2],"legacy":1,"explicit":1}"#.to_vec())
    );
}

/// docs/specs/ivf-quantizer: a quantizer beside a model is refused.
#[test]
fn an_ivf_quantizer_beside_a_model_is_refused() {
    let text = r#"{"properties":{"v":{"type":"knn_vector","dimension":2,"model_id":"m1","method":{"name":"ivf","engine":"extended","parameters":{"quantizer":"erq4"}}}}}"#;
    assert!(Mapping::parse_with(text.as_bytes(), ON).is_err());
}
