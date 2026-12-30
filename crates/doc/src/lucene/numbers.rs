//! The numbering the engine gives fields, and how a vector field is routed.

use std::sync::Arc;

use lucene_codecs::field_infos::FieldInfo;
use lucene_codecs::per_field_knn_vectors::KnnVectorsFormat;
use lucene_codecs::substring::DEFAULT_BLOCK_SHIFT;
use lucene_index::index_writer::{Error as EngineError, IndexWriter};
use lucene_ivf::SharedModel;

use super::fields::{NativeVectorFormat, Shape, Spec, VectorSpec};
use crate::mapping::{Leaf, MappingError};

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
        // A `wildcard` field's attribute routes its values to the trigram format.
        let format = lucene_engine::writer_blob::substring_format(&info);
        let number = self.register_field(info.clone()).map_err(|e| match e {
            EngineError::Explicit(message) => message,
            // ALLOC: error path; one message.
            other => other.to_string(),
        })?;
        if let Some(format) = format {
            self.set_doc_values_format_for_field(&info.name, format);
        }
        Ok(number)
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
        Some(NativeVectorFormat::Ivf) => KnnVectorsFormat::ivf_quantized(128, 0, spec.quantizer),
        Some(NativeVectorFormat::HalfFloat) => {
            KnnVectorsFormat::hnsw_half_float(spec.m, spec.beam_width)
        }
        Some(NativeVectorFormat::Hamming) => {
            KnnVectorsFormat::hnsw_hamming(spec.m, spec.beam_width)
        }
        Some(NativeVectorFormat::DiskHnsw) => {
            KnnVectorsFormat::hnsw_disk(spec.quantizer, spec.m, spec.beam_width)
        }
        Some(NativeVectorFormat::StockFaiss { ef_search }) => {
            KnnVectorsFormat::faiss_stock_hnsw(spec.m, spec.beam_width, ef_search)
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

/// Disk HNSW code quantizers (the IVF wire numbers): one, four or seven bits.
const DISK_HNSW_BBQ: u8 = 0;
const DISK_HNSW_NIBBLE: u8 = 2;
const DISK_HNSW_INT7: u8 = 3;

/// The code quantizer an extended method's mapping names, as the format's wire
/// number (`IVF_QUANTIZERS`): for `ivf` `bbq` (0, the default), `osq4`,
/// `erq2`, `erq3`, `erq4` or `auto`; for `disk_hnsw` `nibble` (the default),
/// `bbq` or `int7`.
pub(super) fn method_quantizer(leaf: &crate::mapping::Leaf) -> u8 {
    use crate::mapping::Value;
    let Some(Value::Method(method)) = leaf.get("method") else {
        return DISK_HNSW_NIBBLE;
    };
    let named = method
        .params
        .as_ref()
        .and_then(|p| p.iter().find(|(k, _)| k == "quantizer"))
        .and_then(|(_, v)| match v {
            crate::mapping::json::Json::Str(q) => Some(q.as_str()),
            _ => None,
        });
    if method.name == "ivf" {
        return match named {
            Some("osq4") => 2,
            Some("erq2") => 4,
            Some("erq3") => 5,
            Some("erq4") => 6,
            Some("auto") => 12,
            _ => 0,
        };
    }
    match named {
        Some("bbq") => DISK_HNSW_BBQ,
        Some("int7") => DISK_HNSW_INT7,
        _ => DISK_HNSW_NIBBLE,
    }
}

/// The shape of a `wildcard` field: blocks of lucene-rust's default size.
pub(super) const WILDCARD_SHAPE: Shape = Shape::Wildcard {
    shift: DEFAULT_BLOCK_SHIFT,
};

/// `info` with the attribute a writer reopened on the index reads to route the
/// field's merges to the trigram format ([`lucene_engine::writer_blob::SUBSTRING_ATTRIBUTE`]).
pub(super) fn wildcard_attribute(info: FieldInfo, shift: u8) -> FieldInfo {
    let attribute = lucene_engine::writer_blob::SUBSTRING_ATTRIBUTE;
    info.with_attributes(vec![(attribute.to_owned(), shift.to_string())])
}

impl Spec {
    /// The field `leaf` maps in `mapping`, whose index sets the block size of
    /// a `wildcard` field, and whether a faiss field writes the stock k-NN
    /// plugin's files.
    pub fn in_mapping(leaf: &Leaf, mapping: &crate::mapping::Mapping) -> Self {
        let mut spec = Self::of(leaf);
        if mapping.writes_stock_vectors()
            && let Some(v) = spec.vector.as_mut()
            && v.native.is_none()
            && let Some(ef_search) = super::stock_faiss::ef_search(leaf)
        {
            v.native = Some(NativeVectorFormat::StockFaiss { ef_search });
        }
        if matches!(spec.shape, Shape::Wildcard { .. }) {
            spec.shape = Shape::Wildcard {
                shift: mapping.limits().wildcard_block_shift,
            };
        }
        spec
    }
}

#[cfg(test)]
mod wildcard_shape_tests {
    use super::*;
    use crate::mapping::{Limits, Mapping, ParseOptions};

    fn shape(limits: Limits) -> Shape {
        let text = br#"{"properties":{"line":{"type":"wildcard"}}}"#;
        let mapping =
            Mapping::parse_limited(text, ParseOptions::STORED, false, limits).expect("parses");
        let leaves = mapping.leaves();
        let (_, leaf) = leaves.first().expect("a leaf");
        Spec::in_mapping(leaf, &mapping).shape
    }

    #[test]
    fn a_wildcard_field_takes_its_block_shift_from_the_index_limits() {
        assert_eq!(shape(Limits::default()), Shape::Wildcard { shift: 5 });
        let small = Limits {
            wildcard_block_shift: 2,
            ..Limits::default()
        };
        assert_eq!(shape(small), Shape::Wildcard { shift: 2 });
    }
}
