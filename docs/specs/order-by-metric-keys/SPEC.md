# Order buckets by a multi-value or sketch metric

## Serves

Dashboards orders a split by the metric the chart shows: `"order":{"1.50":"desc"}` for a Median, `"1.std_deviation"` for a Standard Deviation, `"1"` for a Unique Count. This node refused a key on anything but a `stats`, as if every other metric were single-valued. It also sorted every bucket as NaN under a `cardinality`, `percentiles` or `median_absolute_deviation`, which left them in term order.

## Change

`bucket/sub_order.rs`, as `Aggregator.resolveSortPathOnValidAgg` and the metrics' `value(name)` do at 3.10.0:
- `extended_stats` is multi-valued, by the names of `InternalExtendedStats.Metrics`: `count`, `sum`, `min`, `max`, `avg`, `sum_of_squares`, `variance`, `variance_population`, `variance_sampling`, `std_deviation`, `std_deviation_population`, `std_deviation_sampling`, and `std_upper` and `std_lower` with their `_population` and `_sampling` forms.
- `percentiles` and `percentile_ranks` are multi-valued: the key is a percent or value the request asked for (`hasMetric` is `indexOfKey(keys, Double.parseDouble(name)) >= 0`), and the bucket sorts by that percentile or rank.
- `cardinality` and `median_absolute_deviation` stay single-valued and sort by their value: the estimate, or the deviation (NaN with no value).
- A multi-value metric with no key is refused, as is a name it does not have, with stock's messages. A non-numeric percentile key is refused as an unknown name, where stock fails on parsing the number.

The same sort value orders buckets on the shard and at the coordinator, after the reduce. No blob request, and no new state: the values are those the response already writes.

## Acceptance criteria

- AC-1: a `terms` ordered by each of `percentiles`, `percentile_ranks`, `extended_stats` (several names), `cardinality` and `median_absolute_deviation` lists its buckets in the order of the values it writes, ties by key.
- AC-2: an unknown percentile or `extended_stats` name, a multi-value metric with no key, and a key on a `cardinality` are refused with stock's messages.
- AC-3: across two shards, a numeric `terms` ordered by a percentile lists its buckets by the reduced value.
