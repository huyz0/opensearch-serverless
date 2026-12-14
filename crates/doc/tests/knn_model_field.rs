//! docs/specs/knn-plugin-api AC-33: a `knn_vector` field that names a model
//! is indexed under the model's dimension and space, routed to the shared
//! model's IVF format, when the caller serves models.

use std::sync::{Arc, Mutex};

use lucene_codecs::field_infos::{FieldInfo, VectorSimilarityFunction};
use lucene_codecs::per_field_knn_vectors::{IVF_FLAT_QUANTIZER, IVF_PQ_QUANTIZER};
use lucene_ivf::{SharedModel, Similarity};
use lucene_vector_quant::QuantizerFactory;
use lucene_vector_quant::flat::FlatFactory;
use oss_doc::document;
use oss_doc::lucene::{FieldNumbers, Indexer, Meta, ModelLookup};
use oss_doc::mapping::{Mapping, MappingError, ParseOptions};

const MAPPING: &str = r#"{"properties":{"v":{"type":"knn_vector","model_id":"m"}}}"#;

const MODELS: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: Some(true),
    knn_models: true,
    nested: false,
    geo: false,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn model(id: &str, similarity: Similarity) -> Arc<SharedModel> {
    let quantizer = FlatFactory.read(2, similarity, &[]).unwrap();
    SharedModel::new(
        id,
        7,
        2,
        similarity,
        vec![1.0, 0.0, 0.0, 1.0],
        Arc::from(quantizer),
    )
    .unwrap()
}

struct Lookup(Vec<Arc<SharedModel>>);

impl ModelLookup for Lookup {
    fn model(&self, id: &str) -> Result<Arc<SharedModel>, MappingError> {
        self.0
            .iter()
            .find(|m| m.id() == id)
            .cloned()
            .ok_or_else(|| {
                MappingError::illegal_argument(&format!("Model \"{id}\" does not exist"))
            })
    }
}

#[derive(Default)]
struct Numbers {
    infos: Vec<FieldInfo>,
    graphs: Vec<String>,
    models: Mutex<Vec<(String, String, u8)>>,
}

impl FieldNumbers for Numbers {
    fn number(&mut self, info: FieldInfo) -> Result<i32, String> {
        self.infos.push(info);
        Ok(i32::try_from(self.infos.len()).unwrap())
    }

    fn vector_graph(&mut self, name: &str, _m: i32, _beam_width: i32) {
        self.graphs.push(name.to_owned());
    }

    fn vector_model(
        &mut self,
        name: &str,
        model: &Arc<SharedModel>,
        quantizer: u8,
    ) -> Result<(), String> {
        self.models
            .lock()
            .unwrap()
            .push((name.to_owned(), model.id().to_owned(), quantizer));
        Ok(())
    }
}

fn index(indexer: &mut Indexer, numbers: &mut Numbers, source: &str) -> Result<(), MappingError> {
    let mapping = Mapping::parse_with(MAPPING.as_bytes(), MODELS).unwrap();
    let parsed = document::parse(&mapping, "1", source.as_bytes())?;
    let meta = Meta {
        id: "1",
        seq_no: 0,
        primary_term: 1,
        version: 1,
        source: source.as_bytes(),
    };
    indexer
        .document_with_vectors(numbers, &mapping, &parsed, &meta, None)
        .map(|_| ())
}

fn with(models: Vec<Arc<SharedModel>>) -> Indexer {
    Indexer::new().with_models(Arc::new(Lookup(models)))
}

#[test]
fn a_model_alone_is_a_valid_mapping_when_models_are_served() {
    let mapping = Mapping::parse_with(MAPPING.as_bytes(), MODELS).unwrap();
    assert_eq!(
        mapping.to_json(),
        r#"{"properties":{"v":{"type":"knn_vector","model_id":"m"}}}"#
    );
    let off = ParseOptions {
        knn_models: false,
        ..MODELS
    };
    assert!(
        Mapping::parse_with(MAPPING.as_bytes(), off)
            .unwrap_err()
            .is_unsupported()
    );
}

#[test]
fn the_model_gives_the_field_its_dimension_space_and_format() {
    for (similarity, expected) in [
        (Similarity::Euclidean, VectorSimilarityFunction::Euclidean),
        (
            Similarity::DotProduct,
            VectorSimilarityFunction::MaximumInnerProduct,
        ),
    ] {
        let mut numbers = Numbers::default();
        let mut indexer = with(vec![model("m", similarity)]);
        index(&mut indexer, &mut numbers, r#"{"v":[1,2]}"#).unwrap();
        let info = numbers.infos.iter().find(|i| i.name == "v").unwrap();
        assert_eq!(info.vector_dimension, 2);
        assert_eq!(info.vector_similarity_function, expected);
        assert!(numbers.graphs.is_empty(), "no HNSW graph for a model field");
        assert_eq!(
            *numbers.models.lock().unwrap(),
            vec![("v".to_owned(), "m".to_owned(), IVF_FLAT_QUANTIZER)]
        );
    }
    assert_ne!(IVF_FLAT_QUANTIZER, IVF_PQ_QUANTIZER);
}

#[test]
fn a_vector_of_another_dimension_than_the_models_is_refused() {
    let mut numbers = Numbers::default();
    let mut indexer = with(vec![model("m", Similarity::Euclidean)]);
    let e = index(&mut indexer, &mut numbers, r#"{"v":[1,2,3]}"#).unwrap_err();
    assert!(
        e.reason
            .contains("Vector dimension mismatch. Expected: 2, Given: 3"),
        "{e:?}"
    );
}

#[test]
fn a_model_that_is_not_stored_or_a_lookup_that_is_absent_refuses_the_document() {
    let mut numbers = Numbers::default();
    let e = index(&mut with(vec![]), &mut numbers, r#"{"v":[1,2]}"#).unwrap_err();
    assert!(e.reason.contains(r#"Model "m" does not exist"#), "{e:?}");
    let e = index(&mut Indexer::new(), &mut numbers, r#"{"v":[1,2]}"#).unwrap_err();
    assert!(e.is_unsupported(), "{e:?}");
}

#[test]
fn a_document_without_the_vector_needs_no_model() {
    let mut numbers = Numbers::default();
    index(&mut Indexer::new(), &mut numbers, r#"{"v":null}"#).unwrap();
}

// docs/specs/knn-plugin-api AC-36
#[test]
fn the_models_a_mapping_names_are_listed_once_each_in_order() {
    let text = r#"{"properties":{"b":{"type":"knn_vector","model_id":"m2"},"a":{"type":"knn_vector","model_id":"m1"},"c":{"type":"knn_vector","model_id":"m2"},"d":{"type":"keyword"}}}"#;
    let mapping = Mapping::parse_with(text.as_bytes(), MODELS).unwrap();
    assert_eq!(mapping.model_ids(), ["m1", "m2"]);
    let none = Mapping::parse(br#"{"properties":{"d":{"type":"keyword"}}}"#).unwrap();
    assert!(none.model_ids().is_empty());
}
