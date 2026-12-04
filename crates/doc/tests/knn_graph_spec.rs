//! docs/specs/knn-default-method AC-3: what a `knn_vector` field's graph is
//! built with: the method's space, `m` and `ef_construction`, or the default
//! method's, taking the field's own `space_type`.

use lucene_codecs::field_infos::{FieldInfo, VectorSimilarityFunction};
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
}

impl FieldNumbers for Numbers {
    fn number(&mut self, info: FieldInfo) -> Result<i32, String> {
        self.infos.push(info);
        Ok(i32::try_from(self.infos.len()).unwrap())
    }

    fn vector_graph(&mut self, _name: &str, m: i32, beam_width: i32) {
        self.graphs.push((m, beam_width));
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
