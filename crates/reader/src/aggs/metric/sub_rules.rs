//! Which aggregations may sit under which: the bucket aggregations this node
//! runs sub-aggregations under, and what each may hold.

use crate::aggs::metric::Metric;

/// Whether `metric` is a bucket aggregation this node runs sub-aggregations
/// under.
pub(super) fn holds_subs(metric: Metric) -> bool {
    matches!(
        metric,
        Metric::Terms
            | Metric::Range
            | Metric::DateRange
            | Metric::GeoDistance
            | Metric::Filters
            | Metric::IpRange
            | Metric::Sampler
            | Metric::Filter
            | Metric::Missing
            | Metric::Global
            | Metric::Histogram
            | Metric::DateHistogram
            | Metric::Composite
            | Metric::Nested
            | Metric::ReverseNested
            | Metric::GeohashGrid
            | Metric::GeotileGrid
            | Metric::GeohexGrid
    )
}

/// Whether a bucket aggregation `sub` may sit under the bucket aggregation
/// `parent`: a `range`, `histogram` or `date_histogram` under a `range`,
/// `filters`, `filter`, `histogram`, `date_histogram` or `terms` (which the
/// shard refuses for a keyword field) so far.
pub(super) fn nests_under(sub: Metric, parent: Metric) -> bool {
    let in_nested = matches!(parent, Metric::Nested | Metric::ReverseNested);
    // A `nested` or `reverse_nested` runs beneath another one or a `terms`
    // (a `reverse_nested` outside any `nested` is refused when planned).
    if matches!(sub, Metric::Nested | Metric::ReverseNested) {
        return in_nested || parent == Metric::Terms;
    }
    matches!(
        sub,
        Metric::Range
            | Metric::DateRange
            | Metric::GeoDistance
            | Metric::Filters
            | Metric::IpRange
            | Metric::Sampler
            | Metric::Filter
            | Metric::Missing
            | Metric::Histogram
            | Metric::DateHistogram
    ) && (in_nested
        || matches!(
            parent,
            Metric::Range
                | Metric::DateRange
                | Metric::GeoDistance
                | Metric::Filters
                | Metric::IpRange
                | Metric::Sampler
                | Metric::Filter
                | Metric::Missing
                | Metric::Global
                | Metric::Histogram
                | Metric::DateHistogram
                | Metric::Terms
        ))
}

/// Whether `sub` is a `geo_centroid` or `geo_bounds` under a `parent` whose
/// buckets own engine states for it: a keyword `terms`, a `range`, a
/// `date_range`, a `geo_distance`, `filters`, `filter`, `missing` or `global`.
pub(super) fn geo_under(sub: Metric, parent: Metric) -> bool {
    matches!(sub, Metric::GeoCentroid | Metric::GeoBounds)
        && matches!(
            parent,
            Metric::Terms
                | Metric::Range
                | Metric::DateRange
                | Metric::GeoDistance
                | Metric::Filters
                | Metric::IpRange
                | Metric::Sampler
                | Metric::Filter
                | Metric::Missing
                | Metric::Global
                | Metric::GeohashGrid
                | Metric::GeotileGrid
                | Metric::GeohexGrid
        )
}

/// Whether `metric` is a single-value or stats metric, one of the
/// sub-aggregations of a `terms` this node runs (a `terms` is the other).
pub(super) fn is_scalar(metric: Metric) -> bool {
    matches!(
        metric,
        Metric::Min
            | Metric::Max
            | Metric::Sum
            | Metric::Avg
            | Metric::Stats
            | Metric::ExtendedStats
            | Metric::ValueCount
    )
}

/// Whether `metric` may sit under a `composite`: a scalar metric or a `top_hits`.
pub(super) fn composite_sub(metric: Metric) -> bool {
    is_scalar(metric) || metric == Metric::TopHits
}

/// Whether `sub` is a geo grid under a `parent` of one bucket at the top
/// level (`level` 0), as a map's `filter` around its grid: the grid's cells
/// are its owning bucket's, as at the top level.
pub(super) fn grid_under(sub: Metric, parent: Metric, level: usize) -> bool {
    level == 0
        && matches!(
            sub,
            Metric::GeohashGrid | Metric::GeotileGrid | Metric::GeohexGrid
        )
        && matches!(parent, Metric::Filter | Metric::Global | Metric::Missing)
}

/// Whether `sub` is a `significant_terms` under a `parent` of one bucket at
/// the top level (`level` 0), as a `sampler` or `filter` around it: its
/// foreground is that bucket's documents, its background the shard's, as at
/// the top level.
pub(super) fn significant_under(sub: Metric, parent: Metric, level: usize) -> bool {
    level == 0
        && sub == Metric::SignificantTerms
        && matches!(
            parent,
            Metric::Sampler | Metric::Filter | Metric::Global | Metric::Missing
        )
}
