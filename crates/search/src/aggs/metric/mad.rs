//! A `median_absolute_deviation`'s value
//! (`InternalMedianAbsoluteDeviation.computeMedianAbsoluteDeviation` at
//! OpenSearch 3.10.0): the median of the values' digest, then the median of
//! a second digest that holds each centroid's distance from it, once for
//! each value the centroid holds.

use crate::aggs::metric::tdigest::Digest;

/// The median absolute deviation `digest` approximates; NaN for none.
///
/// Java adds each deviation one value at a time, since `MergingDigest` has
/// no weighted add, so this does too: the work is one add a value the
/// digest holds, and the memory one digest of the same compression.
pub fn median_absolute_deviation(digest: &Digest) -> f64 {
    if digest.size() == 0 {
        return f64::NAN;
    }
    let median = digest.quantile(0.5);
    let mut deviations = Digest::new(digest.public_compression);
    for (count, mean) in digest.centroids() {
        let deviation = (median - mean).abs();
        // ARITH: none; a count is a whole number below 2^31.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        for _ in 0..(count as u32) {
            deviations.add(deviation);
        }
    }
    deviations.settle();
    deviations.quantile(0.5)
}
