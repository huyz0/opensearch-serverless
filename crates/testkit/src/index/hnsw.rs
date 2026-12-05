//! Nondefault graph connectivity for request-memory regression fixtures.

use lucene_codecs::per_field_knn_vectors::KnnVectorsFormat;
use lucene_index::index_writer::IndexWriter;

use super::Spec;

impl Spec {
    /// Builds the vector graph with these native HNSW parameters.
    pub fn with_vector_graph(mut self, max_conn: i32, beam_width: i32) -> Self {
        self.vector_graph = Some((max_conn, beam_width));
        self
    }
}

pub(super) fn configure(writer: &mut IndexWriter<'_>, spec: &Spec) {
    if let Some((max_conn, beam_width)) = spec.vector_graph {
        writer.set_knn_vectors_format_for_field(
            "v",
            KnnVectorsFormat::Hnsw {
                max_conn,
                beam_width,
            },
        );
    }
}

#[cfg(test)]
mod tests;
