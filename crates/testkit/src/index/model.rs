//! A vector field mapped by a trained model.

use std::sync::Arc;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_codecs::per_field_knn_vectors::{
    IVF_FLAT_QUANTIZER, IVF_PQ_QUANTIZER, KnnVectorsFormat,
};
use lucene_index::index_writer::IndexWriter;

use super::Spec;

impl Spec {
    /// Maps the vector field `v` by `model` (`model_id`), written in the IVF
    /// model format with the model's centroids and quantizer. The model is
    /// registered with the engine, which reads its segments back.
    pub fn with_model(mut self, model: Arc<lucene_ivf::SharedModel>) -> Self {
        self.vectors = Some(match model.similarity() {
            lucene_ivf::Similarity::DotProduct | lucene_ivf::Similarity::MaximumInnerProduct => {
                VectorSimilarityFunction::MaximumInnerProduct
            }
            _ => VectorSimilarityFunction::Euclidean,
        });
        self.vector_dimension = model.dimension();
        self.model = Some(model);
        self
    }
}

/// Routes the registered vector field `v` to the model's format, when the spec has a model.
pub(super) fn register(w: &mut IndexWriter<'_>, spec: &Spec) {
    let Some(model) = &spec.model else {
        return;
    };
    let quantizer = if model.quantizer().name() == "pq" {
        IVF_PQ_QUANTIZER
    } else {
        IVF_FLAT_QUANTIZER
    };
    w.set_knn_vectors_format_for_field(
        "v",
        KnnVectorsFormat::ivf_model(0, quantizer).expect("model format"),
    );
    w.set_ivf_model_for_field("v", model);
}
