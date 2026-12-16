//! A trained model blob as the engine's shared model: the coarse centroids
//! and the quantizer every segment of a model-mapped field is encoded against
//! (ADR 0087 decisions 4 and 8).

use std::sync::Arc;

use lucene_ivf::{SharedModel, Similarity};
use lucene_vector_quant::QuantizerFactory;
use lucene_vector_quant::flat::FlatFactory;
use lucene_vector_quant::pq::PqFactory;
use oss_format::{ModelEncoder, ModelSpace, parse_model};

/// The model named `id` held in `blob`, ready for the engine to register.
/// The engine records the blob's own CRC-32 in each segment it writes, so a
/// segment of another model of the same id is refused when it is read.
///
/// # Errors
///
/// A blob that does not parse, or one the engine refuses.
pub fn resident(id: &str, blob: &[u8]) -> Result<Arc<SharedModel>, String> {
    let view = parse_model(blob).map_err(|e| e.to_string())?;
    let header = *view.header();
    let dimension = usize::try_from(header.dimension).map_err(|e| e.to_string())?;
    let nlist = usize::try_from(header.nlist).map_err(|e| e.to_string())?;
    let similarity = match header.space {
        ModelSpace::L2 => Similarity::Euclidean,
        ModelSpace::InnerProduct => Similarity::MaximumInnerProduct,
    };
    // ALLOC: the centroids, nlist x dimension floats, charged to the model pool by the caller.
    let mut centroids = Vec::with_capacity(nlist.saturating_mul(dimension));
    for i in 0..nlist {
        centroids.extend(view.centroid(i).ok_or("the centroids are short")?);
    }
    let quantizer = match header.encoder {
        ModelEncoder::Flat => FlatFactory.read(dimension, similarity, &[]),
        ModelEncoder::Pq { m } => {
            // The engine's state: `m` as a u32, then the codebooks.
            // ALLOC: the codebooks, m x 256 x (dimension / m) floats.
            let mut state = m.to_le_bytes().to_vec();
            for v in view.codebook_floats() {
                state.extend_from_slice(&v.to_le_bytes());
            }
            PqFactory::new(usize::try_from(m).map_err(|e| e.to_string())?)
                .read(dimension, similarity, &state)
        }
    }
    .map_err(|e| e.to_string())?;
    SharedModel::new(
        id,
        view.crc(),
        dimension,
        similarity,
        centroids,
        Arc::from(quantizer),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "knn_model_resident_tests.rs"]
mod tests;
