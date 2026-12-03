//! What a coordinated search reads off the request: its merge order and the
//! `top_hits` aggregation a name picks out.

use oss_coordinator::reduce::hits::SortSpec;
use oss_reader::dsl::SortKey;

pub(super) fn find_top_hits<'a>(
    aggs: &'a [oss_reader::aggs::metric::MetricAgg],
    name: &str,
) -> Option<&'a oss_reader::aggs::metric::TopHitsSpec> {
    aggs.iter().find_map(|a| {
        a.top_hits
            .as_deref()
            .filter(|_| a.name == name)
            .or_else(|| find_top_hits(&a.subs, name))
    })
}

/// The sort the merge orders by; `None` for the score. A keyword's missing
/// value is a null the merge places: first in either direction on `_first`.
pub(super) fn sorts(keys: &[SortKey]) -> Option<Vec<SortSpec>> {
    use oss_reader::dsl::sort_options::Missing;
    let spec = |key: &SortKey| match key {
        SortKey::Score { ascending } | SortKey::Script { ascending, .. } => (*ascending, false),
        SortKey::Field {
            ascending, options, ..
        } => (*ascending, options.missing == Some(Missing::First)),
        SortKey::GeoDistance(sort) => (sort.ascending, false),
    };
    // ALLOC: one entry a sort key, at most the parser's bound.
    (!keys.is_empty()).then(|| {
        keys.iter()
            .map(|key| {
                let (ascending, missing_first) = spec(key);
                SortSpec {
                    descending: !ascending,
                    missing_first,
                }
            })
            .collect()
    })
}
