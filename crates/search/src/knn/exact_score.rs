//! The k-NN plugin's `knn_score` formulas over a document's stored vector:
//! floats big-endian, half floats little-endian, bytes as they are.

use lucene_util::half_float::sortable_short_to_half_float;

use crate::dsl::queries::knn::ScriptSpace;
use crate::mapping::KnnField;

/// How an exact-only field's binary doc value holds a vector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stored {
    /// Four big-endian bytes a component.
    Float,
    /// Two little-endian bytes a component, an IEEE half float.
    HalfFloat,
    /// One signed byte a component.
    Byte,
}

impl Stored {
    /// How `field` stores its vectors.
    pub(super) fn of(field: KnnField) -> Self {
        if field.byte || field.binary {
            Self::Byte
        } else if field.half_float {
            Self::HalfFloat
        } else {
            Self::Float
        }
    }

    /// The bytes of a stored vector of `dimension` components.
    pub(super) fn len(self, dimension: usize) -> usize {
        dimension.saturating_mul(match self {
            Self::Float => 4,
            Self::HalfFloat => 2,
            Self::Byte => 1,
        })
    }
}

// ARITH: float operations follow the stock score formulas, including IEEE overflow.
#[allow(clippy::arithmetic_side_effects)]
pub(super) fn magnitude_squared(vector: &[f32]) -> f32 {
    vector.iter().map(|&value| value * value).sum()
}

/// The script's score of the stored `bytes` against `query`; `bytes` holds
/// as many components as `query` (the caller checks its length).
pub(super) fn score(
    query: &[f32],
    bytes: &[u8],
    query_norm: f32,
    space: ScriptSpace,
    stored: Stored,
) -> f32 {
    match stored {
        Stored::Float => floats(
            query.iter().copied().zip(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|chunk| f32::from_be_bytes(*chunk)),
            ),
            query_norm,
            space,
        ),
        Stored::HalfFloat => floats(
            query
                .iter()
                .copied()
                .zip(bytes.as_chunks::<2>().0.iter().map(|chunk| half(*chunk))),
            query_norm,
            space,
        ),
        Stored::Byte => byte_score(query, bytes, space),
    }
}

/// `KNNVectorAsCollectionOfHalfFloatsSerializer`'s two bytes: low, then high.
fn half(chunk: [u8; 2]) -> f32 {
    let bits = i16::from_le_bytes(chunk);
    // `sortableShortBits` is its own inverse.
    sortable_short_to_half_float(bits ^ ((bits >> 15) & 0x7fff))
}

// ARITH: all intermediates are floats; reciprocal distances have a denominator of at least one.
#[allow(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]
fn floats(pairs: impl Iterator<Item = (f32, f32)>, query_norm: f32, space: ScriptSpace) -> f32 {
    match space {
        ScriptSpace::L2 => {
            let distance: f32 = pairs.map(|(q, v)| (q - v) * (q - v)).sum();
            1.0 / (1.0 + distance)
        }
        ScriptSpace::L1 => {
            let distance: f32 = pairs.map(|(q, v)| (q - v).abs()).sum();
            1.0 / (1.0 + distance)
        }
        ScriptSpace::LInf => {
            let distance = pairs.map(|(q, v)| (q - v).abs()).fold(0.0, f32::max);
            1.0 / (1.0 + distance)
        }
        ScriptSpace::InnerProduct => {
            let dot: f32 = pairs.map(|(q, v)| q * v).sum();
            if dot <= 0.0 {
                1.0 / (1.0 - dot)
            } else {
                1.0 + dot
            }
        }
        ScriptSpace::Cosine => {
            let (dot, input_norm) = pairs.fold((0.0, 0.0), |(dot, norm), (q, v)| {
                (dot + q * v, norm + v * v)
            });
            let norm = query_norm * input_norm;
            let cos = if norm == 0.0 {
                0.0
            } else {
                (f64::from(dot) / f64::from(norm).sqrt()) as f32
            };
            let score = (1.0 + cos) / 2.0;
            if score < 0.0 { 0.0 } else { score }
        }
    }
}

/// The byte formulas: `VectorUtil`'s integer distances and dot products,
/// the L1 and L-inf sums in floats, and a cosine score of `1 + cos`.
// ARITH: a byte difference squared is at most 65,025 and a dimension at
// most 16,000, so the integer sums stay inside i64; the rest are floats.
#[allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]
fn byte_score(query: &[f32], bytes: &[u8], space: ScriptSpace) -> f32 {
    // The query was checked whole and within the byte range.
    let pairs = query
        .iter()
        .zip(bytes)
        .map(|(q, v)| (i64::from(*q as i8), i64::from(*v as i8)));
    match space {
        ScriptSpace::L2 => {
            let distance: i64 = pairs.map(|(q, v)| (q - v) * (q - v)).sum();
            1.0 / (1.0 + distance as i32 as f32)
        }
        ScriptSpace::L1 => {
            let distance = pairs.fold(0.0f32, |sum, (q, v)| sum + ((q - v) as f32).abs());
            1.0 / (1.0 + distance)
        }
        ScriptSpace::LInf => {
            let distance = pairs.fold(0.0f32, |max, (q, v)| max.max(((q - v) as f32).abs()));
            1.0 / (1.0 + distance)
        }
        ScriptSpace::InnerProduct => {
            let dot = pairs.map(|(q, v)| q * v).sum::<i64>() as i32 as f32;
            if dot <= 0.0 {
                1.0 / (1.0 - dot)
            } else {
                1.0 + dot
            }
        }
        ScriptSpace::Cosine => {
            let (dot, query_norm, norm) = pairs.fold((0i64, 0i64, 0i64), |(d, a, b), (q, v)| {
                (d + q * v, a + q * q, b + v * v)
            });
            let cos =
                dot as i32 as f64 / ((query_norm as i32 as f64) * (norm as i32 as f64)).sqrt();
            1.0 + cos as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_scores_are_the_plugins_integer_formulas() {
        let q = [3.0f32, -100.0, 127.0, 0.0];
        let v: Vec<u8> = [1i8, 2, -128, 5].iter().map(|b| *b as u8).collect();
        for (space, expected) in [
            (ScriptSpace::L2, 1.325_223e-5f32),
            (ScriptSpace::L1, 0.002_739_726),
            (ScriptSpace::LInf, 0.003_906_25),
            (ScriptSpace::InnerProduct, 6.077_549_6e-5),
            // `1 + cos`, unlike the float space's halved score.
            (ScriptSpace::Cosine, 0.205_668_63),
        ] {
            let got = score(&q, &v, 0.0, space, Stored::Byte);
            assert_eq!(got.to_bits(), expected.to_bits(), "{space:?}: {got}");
        }
    }

    #[test]
    fn a_fields_data_type_names_how_its_bytes_are_read() {
        let field = KnnField::named(4, None, None);
        assert_eq!(Stored::of(field), Stored::Float);
        assert_eq!(Stored::of(field.with_byte(true)), Stored::Byte);
        assert_eq!(Stored::of(field.with_binary(true)), Stored::Byte);
        assert_eq!(Stored::of(field.with_half_float(true)), Stored::HalfFloat);
    }

    #[test]
    fn half_floats_are_read_low_byte_first() {
        let q = [1.0f32, -2.5];
        let stored = [0x00, 0x3c, 0x00, 0xc1];
        let l2 = score(
            &q,
            &stored,
            magnitude_squared(&q),
            ScriptSpace::L2,
            Stored::HalfFloat,
        );
        assert_eq!(l2, 1.0);
        assert_eq!(Stored::HalfFloat.len(3), 6);
        assert_eq!(Stored::Byte.len(3), 3);
    }
}
