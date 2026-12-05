//! Configured fixture metadata and the physical graph must describe the same search.

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_codecs::hnsw::HnswGraphView;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::FsDirectory;

use crate::TempDir;
use crate::index::{Spec, lucene_files, mapping};

#[test]
fn nondefault_connectivity_reaches_the_written_graph_and_mapping() {
    for (connections, beam) in [(2, 4), (8, 20)] {
        // The native writer omits graphs on tiny fixtures; require a physical graph below.
        let spec = Spec::new("graph", 1536)
            .segments_of(1536)
            .with_vectors(VectorSimilarityFunction::Euclidean)
            .with_vector_dimension(8)
            .with_vector_graph(connections, beam);
        let json = mapping(&spec);
        assert!(json.contains(&format!(r#""m":{connections}"#)), "{json}");
        assert!(
            json.contains(&format!(r#""ef_construction":{beam}"#)),
            "{json}"
        );
        let temp = TempDir::new("fixture-graph");
        for (name, bytes) in lucene_files(&spec) {
            std::fs::write(temp.path().join(name), bytes).unwrap();
        }
        let dir = FsDirectory::open(temp.path());
        let reader = DirectoryReader::open(&dir).unwrap();
        assert_eq!(reader.segment_readers().len(), 1);
        let segment = &reader.segment_readers()[0];
        let info = segment.field_infos().field_by_name("v").unwrap();
        assert_eq!(info.vector_dimension, 8);
        let (_, vectors) = segment.knn_vectors_for(info.number).unwrap().unwrap();
        let vectors = vectors.expect("HNSW reader");
        let graph = vectors.graph(info.number).unwrap().expect("physical graph");
        assert_eq!(graph.max_conn(), connections);
        assert!(graph.size() > 100, "the fixture must contain a real graph");
    }
}
