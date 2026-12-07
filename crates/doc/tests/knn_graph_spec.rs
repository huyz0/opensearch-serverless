//! docs/specs/knn-default-method AC-3: what a `knn_vector` field's graph is
//! built with: the method's space, `m` and `ef_construction`, or the default
//! method's, taking the field's own `space_type`.

use lucene_codecs::field_infos::{FieldInfo, VectorSimilarityFunction};
use lucene_codecs::per_field_knn_vectors::KnnVectorsFormat;
use oss_doc::document;
use oss_doc::lucene::{FieldNumbers, Indexer, Meta};
use oss_doc::mapping::{Mapping, ParseOptions};

const ON: ParseOptions = ParseOptions {
    knn: Some(true),
    knn_models: false,
    nested: false,
    geo: false,
    percolator: false,
};

#[derive(Default)]
struct Numbers {
    infos: Vec<FieldInfo>,
    graphs: Vec<(i32, i32)>,
    formats: Vec<KnnVectorsFormat>,
}

impl FieldNumbers for Numbers {
    fn number(&mut self, info: FieldInfo) -> Result<i32, String> {
        self.infos.push(info);
        Ok(i32::try_from(self.infos.len()).unwrap())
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
            KnnVectorsFormat::hnsw_disk(0, 16, 100).unwrap(),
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

#[test]
fn native_methods_refuse_other_encodings_metrics_and_parameters() {
    for extra in [
        r#""method":{"name":"ivf","engine":"extended"},"data_type":"byte""#,
        r#""method":{"name":"ivf","engine":"extended","space_type":"innerproduct"}"#,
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

#[test]
fn native_multi_fields_cannot_bypass_writer_admission() {
    let raw = br#"{"properties":{"n":{"type":"long","fields":{"v":{"type":"knn_vector","dimension":1,"method":{"name":"ivf","engine":"extended"}}}}}}"#;
    let plain = Mapping::parse_with(b"{}", ON).unwrap();
    for result in [Mapping::parse_with(raw, ON), plain.parse_update(raw, ON)] {
        let error = result.unwrap_err();
        assert!(error.reason.contains("outside multi-fields"), "{error:?}");
    }
}
