# median_absolute_deviation aggregation

## Serves

`median_absolute_deviation`, a metric stock registers that this node refused. It gives a spread of a numeric field that outliers move less than the standard deviation does. Its shard state is the t-digest `percentiles` already collects ([percentiles-agg](../percentiles-agg/SPEC.md)), so it is collected, held and reduced the same way.

## Change

`oss-reader` reads the body as `MedianAbsoluteDeviationAggregationBuilder`'s `ObjectParser` does:

- `field`.
- `compression`: a number or numeric text, default 1000. NaN, infinity or more than 10,000 is refused as not supported, the bound `percentiles` has. One of 0 or less fails as `[median_absolute_deviation] failed to parse field [compression]`, caused by the setter's message `[compression] must be greater than 0. Found [<n>] in [<name>]`.
- An unknown key fails with the "unknown field" message.
- `missing`, read as for the other numeric metrics ([metric-missing](../metric-missing/SPEC.md)); `format`, `value_type` and `script` are refused by name.

The shard collects the field's values into a digest of that compression, as `MedianAbsoluteDeviationAggregator` does. The reduce adds each shard's digest into a new one, in shard order (`InternalMedianAbsoluteDeviation.reduce`). Each is compressed before it is added, as Java's is: Java computes a shard's value when the result is made, and `centroids()` compresses its digest in place. One shard's result is not reduced at all, as `InternalAggregations.reduce` passes a lone metric result through. On one node that is the reader's own answer, and the coordinator passes it through too.

The value is `computeMedianAbsoluteDeviation`:
1. Take the digest's median.
2. Make a second digest of the same compression, holding each centroid's distance from that median, added once for each value the centroid holds.
3. Take the second digest's median.

It is written as `{"value": v}`, or `{"value": null}` with no values. With `typed_keys` the key is `median_absolute_deviation#name`.

A `date` field fails as stock fails it, `Field [f] of type [date] is not supported for aggregation [median_absolute_deviation]`, because the builder registers numbers alone.

**Differs:** a `compression` of NaN, infinity or more than 10,000 is refused here, where stock accepts it (listed in compatibility.md).

**Not changed:**
- A forwarded shard search ([forwarded-aggregations](../forwarded-aggregations/SPEC.md)) does not carry this aggregation.
- It is not served under a bucket aggregation, as `percentiles` is not.

## Acceptance criteria

- AC-1: for each recorded value set and compression, one digest's value gives the bytes Java wrote, and so does a reduce of one shard's result (`fixtures/median-absolute-deviation/java-mad-3.10.0.txt`). This covers 1, 10 and 7 values, negatives, 1,000 to 20,000 values, and compressions 1, 100 and 1000.
- AC-2: no value writes `null`, for a shard and for empty shards reduced. Three shards, one of them empty, reduce to the recorded value. A typed key is `median_absolute_deviation#name`.
- AC-3: `compression` is read as a number or numeric text, with a default of 1000 and a maximum of 10,000. 0 and a negative are refused with the recorded messages under the parse failure. Above 10,000, infinity, NaN, and unknown and unserved keys are refused.
- AC-4: an integer and a double field are read, and a date field is refused with stock's message.
- AC-5: over a REST search the aggregation answers, at the default compression, the value of the field's values, typed or not. A `compression` of 0 is a 400, and so is the aggregation under a `terms`.
- AC-6: the coordinator passes one shard's result through unreduced, and reduces two.

## Test plan

`oss-reader` unit tests in `metric/mad_tests.rs` (AC-1 to AC-4), the node integration test `a_median_absolute_deviation_answers_over_a_numeric_field` (AC-5), and the coordinator test `one_median_absolute_deviation_passes_through_and_two_reduce` (AC-6).

## S3 request budget

None: the field's doc values are read as `percentiles` reads them. LIST 0, HEAD 0, PUT 0, and GETs unchanged.

## Memory and CPU

- **Memory:** a shard holds one digest of the compression (`digest_bytes`, reserved through `state_bytes`). The value is computed from a compressed copy and a second digest of the same size, so three times is reserved. The compression is at most 10,000, as for `percentiles`.
- **CPU:** writing the value adds each value to the second digest one at a time, as stock does, because `MergingDigest` has no weighted add. That is O(values) once a response, the same work stock does.

## Switch

None: it was refused before, and a request without it is unchanged.

## Risks

The fixture is not written by the 3.10.0 jars. Running downloaded jars is not allowed in this sandbox, and the 3.3.0 distribution here predates the change: its `TDigestState` is an `AVLTreeDigest`, and it adds each deviation weighted. `MadRecordings.java` instead copies the 3.10.0 methods (`computeMedianAbsoluteDeviation`, `reduce`, `doXContentBody` and `TDigestState`'s constructor) over the t-digest 3.3 library, which is the version 3.10.0 pins.
