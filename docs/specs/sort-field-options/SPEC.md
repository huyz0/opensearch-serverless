# Sort: a field sort's missing, mode, unmapped_type and numeric_type

## Serves

Query DSL breadth against the Java shell. OpenSearch Dashboards' Discover sends `{"@timestamp":{"order":"desc","unmapped_type":"boolean"}}` on every search, and the reader refused it. Also serves invariant I-13 (REST matches OpenSearch) and ADR 0004 (bounded memory).

## Change

A field sort reads `missing`, `mode`, `unmapped_type` and `numeric_type` as `FieldSortBuilder.PARSER` reads them (`crates/search/src/dsl/sort_options.rs`). It builds them as `FieldSortBuilder.build`, `IndexFieldData.sortField` and `XFieldComparatorSource.missingObject` do at OpenSearch 3.10.0 (`crates/search/src/search_sort_field.rs`):

- **`unmapped_type`.** A field this index does not map sorts as the named type's field `__anonymous_<type>`. It has no values, so every document sorts as missing.
  - `long` and `date` sort as longs. `boolean` and the integer types sort as ints, `float` and `half_float` as floats, `double` as doubles, and `keyword` (or `string`) as terms.
  - `text` and `geo_point` are refused as they are on a mapped field, and `scaled_float` with `Field [scaling_factor] is required`.
  - An unknown type gives `No mapper found for type [...]`.
  - Without `unmapped_type` the refusal stays `No mapping found for [...] in order to sort on`.
- **`missing`.** `_last` is the default, or `_first`, or a value. A number is read as `Number.longValue()` (or `intValue()` and so on) reads it, and a string as `Long.parseLong`, `Integer.parseInt` or `Double.parseDouble` read it. A bad string is refused with `number_format_exception`. On a keyword, `_first` and `_last` are served.
- **`mode`.** `min`, `max`, `sum`, `avg` or `median`. Without one, a descending sort takes a document's greatest value and an ascending sort its least (`localSortMode`), on numbers and keywords alike. `sum`, `avg` and `median` on a keyword give `we only support AVG, MEDIAN and SUM on number based fields`.
- **`numeric_type`.** `long`, `double`, `date` or `date_nanos`.
  - On a non-numeric field it gives `[numeric_type] option cannot be set on a non-numeric field, got <type>`.
  - Integer, long and date fields sort as doubles under `double` and as longs under `long` or `date`.
  - A double or scaled field sorts as itself under `double`.
- **`format` and `sort_mode`.** Stock's field sort declares neither, so each is refused as an unknown field. They had been listed as known and refused as unsupported.
- **Errors.** A value of the wrong kind is refused with `ObjectParser`'s message, and a bad `mode` or `numeric_type` is wrapped in `failed to parse field [...]`.

## Acceptance criteria

- AC-1: the four options are read, with the defaults and values above. A bad `mode` or `numeric_type`, a value of the wrong kind, and `format` are refused with Java's messages.
- AC-2: an unmapped field with `unmapped_type` sorts every document as that type's missing value: `Integer.MIN_VALUE` descending and `Integer.MAX_VALUE` ascending for `boolean`, whose field data is ints. A mapped field ignores it. Each of these is refused with Java's message: an unknown type, `scaled_float` and `text`.
- AC-3: the default mode is `max` descending and `min` ascending. Each named mode picks its selector. `sum`, `avg` and `median` on a keyword are refused with Java's message.
- AC-4: `missing` puts missing values first or last in either order, also across shards when the coordinator merges a keyword's missing values, or sorts them as the given value, parsed as Java parses it. A bad value is refused with `number_format_exception`.
- AC-5: `numeric_type` sorts an integral field as doubles or longs, and refuses a non-numeric field with Java's message.
- AC-6: end to end, Discover's sort on an index without `@timestamp` answers 200 with `Integer.MIN_VALUE` (-2147483648) as each hit's sort value. `missing` with `unmapped_type`, and `numeric_type: double`, change the hits' sort values as stock does.

## Test plan

- AC-1 is covered by `crates/search/src/dsl/sort_options_tests.rs`.
- AC-2 to AC-5 are covered by `crates/search/src/search_sort_tests.rs`, and AC-6 by `crates/node/tests/it/search_sort_options.rs`. AC-4 across shards, and the default mode on a multi-valued keyword, are covered by `crates/node/tests/it/sort_missing_first.rs` over three shards.
- Planted faults turned the tests red:
  - the old default mode (`min` in both orders);
  - missing values that ignore the order.

## S3 request budget

None. A sort reads the doc values the search already opens. An unmapped field reads nothing. Idle: 0.

## Switch

None. Options that were refused are now served as OpenSearch serves them. The default mode on a descending sort of a multi-valued field now takes the greatest value, as stock does; it took the least before. A `search_after` cursor taken from a descending multi-valued sort on a node without this change holds the least value, so a page asked of a node with it can repeat or skip hits while the two run side by side.

## Risks

- Memory: unchanged. One option set per sort key, bounded by `MAX_SORT_KEYS`.

Differs from OpenSearch:
- A keyword sort with a `missing` value other than `_first` or `_last` is refused as unsupported.
- `numeric_type` is refused as unsupported where it would cast a floating-point field to `long`, or a `float` or `half_float` to `double`. It is also refused for `date_nanos`.
- These options on a nested sort are refused as unsupported.
- An `unmapped_type` naming a type this reader does not sort (`ip`, `unsigned_long`, `date_nanos`, `binary`, `object` and the others listed in `unmapped_field`) is refused as unsupported, where stock gives each type's own error or a sort.
