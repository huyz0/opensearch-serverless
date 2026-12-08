//! The numbering the engine gives fields, and how a vector field is routed.

use std::sync::Arc;

use lucene_codecs::field_infos::FieldInfo;
use lucene_codecs::per_field_knn_vectors::KnnVectorsFormat;
use lucene_index::index_writer::{Error as EngineError, IndexWriter};
use lucene_ivf::SharedModel;

use super::fields::{NativeVectorFormat, VectorSpec};
use crate::mapping::MappingError;

/// Where a field's number comes from: the engine's field numbers, which
/// hold for every segment of an index writer and refuse a field whose
/// schema changes (`FieldInfos.FieldNumbers.addOrGet` and
/// `verifySameSchema`).
pub trait FieldNumbers {
    /// The number of the field `info` describes, registering it on first
    /// sight; `info.number` is ignored.
    ///
    /// # Errors
    ///
    /// The engine's message when the field's schema differs from the one
    /// it was registered with.
    fn number(&mut self, info: FieldInfo) -> Result<i32, String>;

    /// Routes the vector field `name` to an HNSW graph of `m` connections a
    /// node and `beam_width`, as `PerFieldKnnVectorsFormat` does.
    fn vector_graph(&mut self, _name: &str, _m: i32, _beam_width: i32) {}

    /// Routes the vector field to an explicitly selected native segment format.
    fn vector_format(&mut self, _name: &str, _format: KnnVectorsFormat) {}

    /// Routes the vector field `name` to the shared `model`'s IVF format
    /// with the wire number `quantizer`.
    ///
    /// # Errors
    ///
    /// The engine's message when the format is refused.
    fn vector_model(
        &mut self,
        _name: &str,
        _model: &Arc<SharedModel>,
        _quantizer: u8,
    ) -> Result<(), String> {
        Ok(())
    }
}

impl FieldNumbers for IndexWriter<'_> {
    fn number(&mut self, info: FieldInfo) -> Result<i32, String> {
        self.register_field(info).map_err(|e| match e {
            EngineError::Explicit(message) => message,
            // ALLOC: error path; one message.
            other => other.to_string(),
        })
    }

    fn vector_graph(&mut self, name: &str, m: i32, beam_width: i32) {
        self.set_knn_vectors_format_for_field(
            name,
            KnnVectorsFormat::Hnsw {
                max_conn: m,
                beam_width,
            },
        );
    }

    fn vector_format(&mut self, name: &str, format: KnnVectorsFormat) {
        self.set_knn_vectors_format_for_field(name, format);
    }

    fn vector_model(
        &mut self,
        name: &str,
        model: &Arc<SharedModel>,
        quantizer: u8,
    ) -> Result<(), String> {
        let format = KnnVectorsFormat::ivf_model(0, quantizer).map_err(|e| e.to_string())?;
        self.set_knn_vectors_format_for_field(name, format);
        self.set_ivf_model_for_field(name, model);
        Ok(())
    }
}

pub(super) fn configure_vector(
    numbers: &mut dyn FieldNumbers,
    name: &str,
    spec: VectorSpec,
) -> Result<(), MappingError> {
    let format = match spec.native {
        Some(NativeVectorFormat::Ivf) => KnnVectorsFormat::ivf(128, 0),
        Some(NativeVectorFormat::HalfFloat) => {
            KnnVectorsFormat::hnsw_half_float(spec.m, spec.beam_width)
        }
        Some(NativeVectorFormat::Hamming) => {
            KnnVectorsFormat::hnsw_hamming(spec.m, spec.beam_width)
        }
        Some(NativeVectorFormat::DiskHnsw) => {
            KnnVectorsFormat::hnsw_disk(spec.quantizer, spec.m, spec.beam_width)
        }
        None => {
            numbers.vector_graph(name, spec.m, spec.beam_width);
            return Ok(());
        }
    };
    // ALLOC: one error message when the codec cannot support the configuration.
    let format = format.map_err(|e| MappingError::illegal_state(&e.to_string()))?;
    numbers.vector_format(name, format);
    Ok(())
}
