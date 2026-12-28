//! The instant `now` means in a search's date math, set once for every
//! shard of the search.

use super::SearchSource;
use crate::aggs::metric::MetricAgg;

impl SearchSource {
    /// Sets the instant `now` means in the request's date math, and reads
    /// each aggregation's date math bounds at it, so every shard reads the
    /// same instant.
    pub fn set_now(&mut self, now: i64) {
        self.now_millis = Some(now);
        resolve_now(&mut self.aggs, now);
    }
}

/// Reads the date math bounds of `aggs` and their sub-aggregations at `now`.
fn resolve_now(aggs: &mut [MetricAgg], now: i64) {
    for agg in aggs {
        if let Some(range) = agg.range.as_deref_mut() {
            range.resolve_now(now);
        }
        resolve_now(&mut agg.subs, now);
    }
}
