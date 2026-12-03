# ip_range aggregation

## Serves

The `ip_range` aggregation, which was refused as not supported: documents counted in ranges of addresses and in CIDR blocks, with sub-aggregations, as a dashboard's "traffic by subnet" panel asks.

## Change

`IpRangeAggregationBuilder` and `BinaryRangeAggregator` at OpenSearch 3.10.0:

- The body takes `field`, `keyed` and `ranges`. A range takes `key`, `from` and `to` (an address or null), or `mask` (a CIDR block, keyed by its text unless a key is given). An address that does not parse, a bad block, an unknown range parameter and a range that is not an object fail as `[ip_range] failed to parse field [ranges]` with stock's cause. No ranges, no field, `script` and an unknown key are refused with stock's messages; `missing` and `value_type` as not supported yet.
- A block's range runs from its first address to the address after its last, an open end where that is `::` or past the last address.
- The ranges are sorted as `RANGE_COMPARATOR` sorts them: by `from`, none first, then by `to`, none last. A range without a key is keyed `from-to`, `*` for an open end, each bound written as `toAddrString` writes it.
- Each range counts as the filter `range { field: { gte: from, lt: to } }` through the `filters` machinery: a document counts once in a range when any of its addresses falls inside, as `BinaryRangeAggregator` counts it, and sub-aggregations run under each bucket as under a `filters`.
- A bucket writes `key` (unless keyed), `from` and `to` where set, and `doc_count`. An unmapped field gives every range a count of 0. A field of another type is refused with "Field [x] of type [t] is not supported for aggregation [ip_range]".

## Acceptance criteria

- AC-1: ranges and blocks count the addresses inside them, sorted and keyed as stock sorts and keys them, over two shards, with a metric under each bucket.
- AC-2: a keyed `ip_range` writes an object named by the keys; an unmapped field answers its ranges with a count of 0.
- AC-3: a field of another type is refused with stock's message.
- AC-4: bad bodies are refused with stock's messages and wrapping.
- AC-5: a bucket writes its key unless keyed, then the bounds it has, then its count.

## Test plan

`crates/node/tests/server/boot_ip_search.rs` (AC-1 to AC-3) and `crates/reader/src/aggs/bucket/ip_range_parse_tests.rs` (AC-1's order and keys, AC-4, AC-5).

## S3 request budget

None: the range filters read the point tree of segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

One range filter and two bound texts a range, bounded by the body's recording and the bucket limit. Each range walks the point tree once, as a `filters` bucket does; stock reads doc values instead, which is a walk of every match's values per segment.

## Switch

None: the aggregation was refused before.

## Risks

The field must be indexed: a field with doc values alone is refused by its range query as not searchable, where stock counts from doc values.
