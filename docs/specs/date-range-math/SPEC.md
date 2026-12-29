# `date_range` bounds take date math

## Serves

The stock compatibility sweep (2026-12-02): Dashboards' Date Range bucket aggregation sends bounds such as `now-1w/w` and `now`, and its default ranges are date math. A `date_range` bound with date math (`now`, `||`) was refused with 400 "not supported by this node yet".

## Change

- A `date_range` bound in date math is checked when the body is parsed (a bad expression is refused there, as a date that does not parse is) and kept as text.
- `SearchSource::set_now` reads every such bound, in aggregations and their sub-aggregations, at the instant the request was stamped with, not rounded up, as `DateRangeAggregationBuilder` reads them with the shard's `nowInMillis`; then the ranges sort as `sortRanges` sorts them. The node stamps a request once where it arrives (a forwarded search carries its coordinator's instant), so every shard reads the same instant.
- A search that reaches a shard unstamped reads the bounds at that shard's clock.

No switch: the old answer was a refusal, and the work is one date parse a bound.

## Acceptance criteria

- AC-1: `now`, `now-1d/d` and `<date>||+1d` bounds, in an aggregation or a sub-aggregation, read at the instant given to `set_now`, and the ranges sort afterwards.
- AC-2: a bound with bad date math is refused when the body is parsed.
- AC-3: bounds never given an instant are read at the shard's clock.
- AC-4: over REST on three shards, a `date_range` of `now-1d/d` and `now` counts each document once in the right bucket.

## Tests

`crates/search/src/aggs/bucket/date_range_math_tests.rs` (AC-1 to AC-3); `crates/node/tests/it/date_range_math.rs` over the emulated cluster (AC-4).

## S3 request budget

None: the bounds are read in memory before the shards are asked.

## Risks

A `time_zone` on `date_range` rounds `now/d` on the zone's days ([date-range-time-zone](../date-range-time-zone/SPEC.md)). A bound with date math under a `format` is not checked against the format (the format only prints here).
