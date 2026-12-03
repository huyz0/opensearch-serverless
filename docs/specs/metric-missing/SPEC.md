# `missing` on the numeric metrics

## Serves

`missing` on `min`, `max`, `sum`, `avg`, `stats`, `extended_stats`, `value_count`, `median_absolute_deviation`, `percentiles` and `percentile_ranks`, which this node refused by name. Stock reads it as the value a document without one has (`ValuesSourceConfig.resolve`, `CoreValuesSourceType.NUMERIC.replaceMissing`, `MissingValues.replaceMissing`). Dashboards visualisations send it, so a refusal breaks a chart that stock draws.

## Change

`oss-reader` reads `missing` as Java's `objectText` reads it: a number, a string or a boolean, kept as written. An object or array fails as `[<metric>] missing doesn't support values of type: <token>`. `cardinality` still refuses it at parse.

Once the field resolves to one the aggregation reads, after its type and doc-values checks, the value is parsed as `Double.parseDouble` parses it. Text it cannot parse fails the shard with `number_format_exception` `For input string: "<text>"`, as stock's does. Then:

- A `double` field: each document without a value reads the double, as stock's `doubleValues` give it.
- An integer or `long` field: it reads the double, when the double is a long (`5`, `"2.0"`). A `value_count` reads stock's `longValues` and only counts, so it takes any value.
- A `float` field: it reads the double, when the double is exactly a float.

The engine takes the value in the column's encoding (the sortable long or int), so collecting costs nothing more than a branch a document. A document with a value keeps it.

**Differs**, each refused with `illegal_argument_exception` `the [missing] of a [<metric>] aggregation<what> is not supported by this node yet`:
- an integer or `long` field and a value that is not a long (a fraction, NaN, or beyond a long), on any metric but `value_count`: stock reads the double itself, which the long column cannot hold: ` over the long field [f]`;
- a `float` field and a value that is not exactly a float, which stock reads unrounded: ` over the float field [f]`;
- a `half_float` or `scaled_float` field, which has no exact encoding of an arbitrary double: ` over the <type> field [f]`;
- a `date` field, whose `missing` is a date in the field's format: ` over the date field [f]`;
- an unmapped field or a script, where stock gives every document the value: ` without a mapped field`, or ` over a script`. Text that does not parse fails with `number_format_exception` first, as stock parses it on those values sources too.

`percentiles` and `percentile_ranks` take it as the others do (their own parser, the same check and encoding), added after the first eight.

**Not changed:** `cardinality` still refuses `missing`; the bucket aggregations keep their own rules.

## Acceptance criteria

- AC-1: over a mapped field no document holds, `avg`, `sum`, `min`, `max`, `value_count`, `stats`, `extended_stats` and `median_absolute_deviation` answer as if every document held the `missing` value: an integral value on a `long` field, negative and positive values on `double` and `float` fields, numeric text, and a fraction under `value_count` of a `long` field. Over a field every document holds, the answer is unchanged.
- AC-2: unparseable text and a boolean fail with `number_format_exception`, over an unmapped field too. A fraction, NaN or 1e19 over a `long` field, a float field with a value that is not a float, a `half_float`, `scaled_float` or `date` field, an unmapped field and a script are refused with the messages above. A field the aggregation does not read still fails with its own message.
- AC-3: an object `missing` fails at parse with the "doesn't support values of type" message; `format` and `value_type` are still refused by name.
- AC-4: `percentiles` and `percentile_ranks` over a field no document holds collect the `missing` value for every document; a fraction over a `long` field is refused as for the others; an object `missing` fails at parse.

## Test plan

`oss-reader` unit tests in `metric/missing_tests.rs` (AC-1, AC-2, AC-4), `metric/percentiles_tests.rs` (AC-4) and `metric/tests.rs`, `extended_stats_tests.rs` and `mad_tests.rs` (AC-3).

## S3 request budget

No new request kind: LIST 0, HEAD 0, PUT 0. A top-level `min` or `max` with `missing` reads the field's doc values instead of the points shortcut, as the engine does whenever a missing value is set: the same blobs, so the GET count is unchanged, but more bytes of them on a cold cache.

## Memory and CPU

No allocation on the search path: the value is one `i64` in the aggregation's column node. Parsing the text is once a shard. Collecting adds one branch for a document without a value, which already exists in the engine for bucket `missing`.

## Switch

None: stock behaviour where this node refused, at no measured cost.
