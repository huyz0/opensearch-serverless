//! A `knn_vector` field that names a trained model: the model's dimension,
//! space and format become the field's.

use std::sync::Arc;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_codecs::per_field_knn_vectors::{IVF_FLAT_QUANTIZER, IVF_PQ_QUANTIZER};
use lucene_ivf::SharedModel;

use crate::document::FieldValue;
use crate::mapping::{MappingError, Value};

use super::Indexer;
use super::fields::{ModelSpec, Spec, VectorSpec};

/// The models a `knn_vector` field names, by id.
pub trait ModelLookup: Send + Sync {
    /// The shared model `id`, registered with the engine so the segments
    /// written under it can be read.
    ///
    /// # Errors
    ///
    /// The plugin's refusal when the model does not exist or is not usable.
    fn model(&self, id: &str) -> Result<Arc<SharedModel>, MappingError>;
}

impl Indexer {
    /// The shared model the field `leaf` names, when it names one and `value`
    /// is a vector: `spec` takes the model's dimension, space and format, and
    /// the vector is checked against the dimension.
    pub(super) fn model_of(
        &self,
        leaf: &crate::mapping::Leaf,
        value: &FieldValue,
        spec: &mut Spec,
    ) -> Result<Option<Arc<SharedModel>>, MappingError> {
        let Some(id) = leaf.get("model_id").and_then(Value::text) else {
            return Ok(None);
        };
        if matches!(leaf.get("data_type"), Some(Value::Str(t)) if t == "BYTE") {
            return Err(MappingError::unsupported(
                "knn_vector byte vectors with a model_id",
            ));
        }
        let Some(lookup) = &self.models else {
            return Err(MappingError::unsupported("knn_vector with a model_id"));
        };
        let model = lookup.model(id)?;
        let dimension = i32::try_from(model.dimension())
            .map_err(|_| MappingError::illegal_state("a model's dimension is too large"))?;
        if let FieldValue::Vector(components) = value
            && components.len() != model.dimension()
        {
            return Err(MappingError::illegal_argument(&format!(
                "Vector dimension mismatch. Expected: {dimension}, Given: {}",
                components.len()
            )));
        }
        let similarity = match model.similarity() {
            lucene_ivf::Similarity::DotProduct | lucene_ivf::Similarity::MaximumInnerProduct => {
                VectorSimilarityFunction::MaximumInnerProduct
            }
            _ => VectorSimilarityFunction::Euclidean,
        };
        let quantizer = if model.quantizer().name() == "pq" {
            IVF_PQ_QUANTIZER
        } else {
            IVF_FLAT_QUANTIZER
        };
        spec.vector = Some(VectorSpec {
            dimension,
            similarity,
            m: 0,
            beam_width: 0,
            byte: false,
            quantizer: 0,
            native: None,
            model: Some(ModelSpec {
                quantizer,
                crc: model.crc(),
            }),
        });
        Ok(Some(model))
    }
}
