//! `resident`'s tests; compiled only under `#[cfg(test)]`.

use oss_format::ModelSpace;

use super::*;
use crate::knn_trainer::{TrainSpec, train};

fn sample() -> Vec<f32> {
    let mut out = Vec::new();
    let mut state = 11u32;
    for c in [0.0f32, 10.0, -10.0] {
        for _ in 0..300 {
            for j in 0..4 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                out.push(c + j as f32 + ((state >> 16) as f32 / 65_536.0 - 0.5) * 0.1);
            }
        }
    }
    out
}

fn spec(space: ModelSpace, pq_m: Option<usize>) -> TrainSpec {
    TrainSpec {
        dimension: 4,
        nlist: 3,
        space,
        pq_m,
        points_per_centroid: 256,
    }
}

// docs/specs/knn-plugin-api AC-29
#[test]
fn a_flat_and_a_pq_blob_become_models_of_their_shape_and_checksum() {
    for (space, similarity) in [
        (ModelSpace::L2, Similarity::Euclidean),
        (ModelSpace::InnerProduct, Similarity::MaximumInnerProduct),
    ] {
        for (pq_m, name) in [(None, "flat"), (Some(2), "pq")] {
            let blob = train(&sample(), &spec(space, pq_m)).unwrap();
            let model = resident("m1", &blob).unwrap();
            assert_eq!(model.id(), "m1");
            assert_eq!(model.nlist(), 3);
            assert_eq!(model.dimension(), 4);
            assert_eq!(model.similarity(), similarity);
            assert_eq!(model.quantizer().name(), name);
            assert_eq!(model.crc(), parse_model(&blob).unwrap().crc());
        }
    }
}

// docs/specs/knn-plugin-api AC-29
#[test]
fn a_blob_that_does_not_parse_is_refused() {
    let mut blob = train(&sample(), &spec(ModelSpace::L2, None)).unwrap();
    assert!(resident("m1", &blob[..blob.len() - 1]).is_err());
    blob[20] ^= 1;
    assert!(resident("m1", &blob).is_err());
}
