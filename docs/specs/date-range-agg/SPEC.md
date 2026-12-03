# Reader: `date_range` aggregation

## Serves

Roadmap R10.2: OpenSearch's `date_range` bucket aggregation of a single-shard `_search`, with a shard-level result a coordinator reduces across shards (I-13, REST matches OpenSearch; ADR 0004, bounded memory).

## Change

`oss-reader` parses `date_range` (as `DateRangeAggregationBuilder` does at OpenSearch 3.10.0) and serves it through the `range` machinery of [range-agg](../range-agg/SPEC.md): the same spec, shard node, result, reduce and answer. The only difference is the bounds: a `from` or `to` may be text, a date in the default format (`strict_date_optional_time` or epoch milliseconds, as a `range` query's bound reads it), read as epoch milliseconds, or a number of epoch milliseconds. A date field's buckets already carry `from_as_string`, `to_as_string` and a generated key of the formatted bounds.

Served keys: `field`, `keyed`, `ranges` with `key`, `from` and `to`. `format` (a date pattern this node prints, as `date_histogram`'s is) prints each bound's `from_as_string` and `to_as_string` and the generated key. A text bound under a `format` is served when the format prints its parsed instant as the very text given, and refused otherwise (the node prints a format, it does not parse one). Not in this change, each refused with "not supported by this node yet": `missing`, `value_type`, and `script`; `time_zone` is served by [date-range-time-zone](../date-range-time-zone/SPEC.md). A bound with date math (`now`, `||`) is served by [date-range-math](../date-range-math/SPEC.md).

## Acceptance criteria

- AC-1: a `date_range` body parses as a `range`'s does, a text bound to epoch milliseconds; a text that is no date fails as a date field's parse fails; every unserved key above is refused as not supported yet (date math in a bound is served since [date-range-math](../date-range-math/SPEC.md)); an unknown key and the other errors name `[date_range]`.
- AC-2: each range counts the matching documents with `from <= value < to`, bounds given as dates or numbers.
- AC-4: a `date_range` with a `format` writes `from_as_string`, `to_as_string` and the generated key in that format, replaying what stock 3.10.0 recorded (`fixtures/compat/search-breadth-gaps/bucket-aggs.json`, step `date_range`); a text bound the format does not print back as given, an unprintable pattern and `format` on a `range` are refused as not supported yet.
- AC-3: the result, reduce and answer are a `range`'s; a `date_range` of a date field writes `from_as_string`, `to_as_string` and the generated key as the `range` does.

## Test plan

Unit tests in `aggs/bucket/date_range_tests.rs` (AC-1) and over an `oss-testkit` index whose long field `n` stands in for a date field (AC-2, AC-3). Expected values come from reading `DateRangeAggregationBuilder` and `RangeAggregator` at 3.10.0; no stock recording exists yet.

## S3 request budget

Unchanged from `range`: LIST 0, HEAD 0, PUT 0; an idle index makes none.

## Switch

None: a `date_range` aggregation was refused before, and one without is unchanged.

## Risks

No stock 3.10.0 recording backs these steps. Both bounds are read without rounding up (a date missing its time starts the day); the Java's rounding of `to` is read from the source, not recorded.
