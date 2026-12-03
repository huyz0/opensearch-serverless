# boolean field: queries, fetch, sort and aggregations

## Serves

The reader treated a `boolean` field as unsupported everywhere: a `term` filter on it, a Dashboards filter pill on it, an `exists` on it, its `docvalue_fields` and its `fields` were all refused as not supported by this node yet. The writer already indexes it: the term `T` or `F` and a sorted numeric doc value of 1 or 0.

## Change

`BooleanFieldMapper.BooleanFieldType` at OpenSearch 3.10.0:

- `indexedValueForSearch`: a boolean, or the text `true` or `false`; any other value (`TRUE`, `1`, `yes`, the empty text) is refused with "Can't parse boolean value [x], expected [true] or [false]".
- `term` and `match` are the term query of `T` or `F`, scored as a term query is.
- `terms` is one term, every document with a value when both values are asked, or no document.
- `range` takes an open end as `false` below and `true` above, both included: it matches one term, every document with a value, or none, as `rangeQuery` decides.
- `exists` reads the doc values.
- `docvalue_fields` writes `true` or `false` from the doc value; a format is refused with "Field [x] of type [boolean] does not support custom formats".
- `fields` reads the source as `parseSourceValue` does: a boolean, or the text `true`, `false` or empty (`false`); a format is refused with "Field [x] of type [boolean] doesn't support formats."
- A sort reads the doc values as longs (`fielddataBuilder`, `NumericType.BOOLEAN`): `false` (0) before `true` (1), missing values last, each hit's sort value 0 or 1.
- `terms`, `histogram`, `min`, `max`, `sum`, `avg`, `stats`, `value_count` and `cardinality` read the doc values 1 and 0 with `DocValueFormat.BOOLEAN`: each key also as `key_as_string`, each metric's value also as `value_as_string` (`min_as_string` and so on for `stats`), `true` when not 0.
- The other aggregations stay refused as not supported yet, as does a `missing` value (stock parses it as `true` or `false`) and a boolean field's result forwarded on the shard-search wire, which writes the raw and the date formats alone.

## Acceptance criteria

- AC-1: on a booted node, `term`, `terms`, `match`, `match_phrase`, `range` and `exists` on a boolean field match the documents stock matches, and a value that is not a boolean is refused with stock's message.
- AC-2: `docvalue_fields` and `fields` write `true` or `false`, a source empty string as `false`, and a format is refused with stock's messages.
- AC-3: the value parsing, `terms` and `range` rules match `BooleanFieldType`'s, case by case.
- AC-4: on a booted node, a sort on a boolean field orders `false`, `true`, then missing, ascending and descending, with sort values 0 and 1.
- AC-5: on a booted node, `terms`, `histogram` (keyed or not), `min`, `max`, `sum`, `avg`, `stats`, `value_count` and `cardinality` of a boolean field answer stock's body, a `range` and a `missing` value are refused as not supported yet, and a boolean result is refused on the shard-search wire.

## Test plan

`crates/node/tests/server/boot_boolean_search.rs` (AC-1, AC-2, AC-4, AC-5), `crates/node/src/search_shard_action/answer_value.rs` (AC-5's wire refusal) and `crates/reader/src/boolean_query_tests.rs` (AC-3).

## S3 request budget

None: the queries read the postings and doc values of segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

One term query, or a doc-values exists query, a clause; one byte a fetched value. No more than a keyword term query. A sort or aggregation reads the field's numeric doc values as a long field's: the same CPU and memory as a sort or aggregation of a long field.

## Switch

None: the field type was refused before.

## Risks

A boolean field that is not indexed but has doc values is still refused, where stock searches its doc values.
