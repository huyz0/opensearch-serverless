# ip field: terms and cardinality aggregations

## Serves

`terms` and `cardinality` over an `ip` field, which the reader refused: a dashboard's "top client addresses" table and its count of distinct addresses. Sorting on the field and `ip_range` are the next slices.

## Change

At OpenSearch 3.10.0, an `ip` field's values source is the field's sorted-set bytes, and `DocValueFormat.IP` writes a key as `InetAddresses.toAddrString` text:

- A `terms` over the field runs as a keyword's: global ordinals over the 16-byte doc values, its sub-aggregations, order and limits unchanged. Each key travels between shard and reduce as lower-case hex, which orders as the bytes do, so buckets merge across shards and order by `_key` as stock orders them; the response writes the address.
- A `cardinality` over the field hashes the bytes as it hashes a keyword's.
- `include`, `exclude` and `missing` on such a `terms` are refused as not supported yet. Another aggregation that stock does not register for `ip` (`avg`, `histogram`, `range` and the like) is refused with stock's "Field [x] of type [ip] is not supported for aggregation [y]"; `significant_terms`, `rare_terms` and a `composite` source over the field stay refused as not supported yet.
- A `value_count` over the field, or over a `keyword` field, counts each document's distinct values, as `ValueCountAggregator` counts `docValueCount` over the `Bytes` values source. Only the count matters, so the segment's own ordinals stand in for the bytes: no term is read and no global ordinals are built. It runs at the top level and under any bucket. Its `missing` is refused as not supported yet, before the text is parsed, since stock takes the text as a value of the field.

A `terms` is marked as one over an `ip` field once at the start of the shard's collection, so every path that builds its buckets keys them the same way.

## Acceptance criteria

- AC-1: a `terms` over an `ip` field answers each address as its text, ordered by key as the bytes order (IPv4 before IPv6), merged across two shards.
- AC-2: a `terms` over an `ip` field under a keyword `terms`, with a metric under it, answers per bucket.
- AC-3: a `cardinality` over an `ip` field counts the distinct addresses.
- AC-4: `avg` over the field is refused with stock's message; `include` on its `terms` and a `composite` source over it are refused as not supported yet.
- AC-5: a key holds the address's bytes as hex, which orders as the bytes do, and a key without an address is written as it is.
- AC-6: a `value_count` over an `ip` field and over a `keyword` field counts the documents' values, summed across two shards, at the top level, under a keyword `terms` and under a `histogram`, a value repeated in one document counted once; its `missing` is refused as not supported yet.

## Test plan

`crates/node/tests/server/boot_ip_search.rs` (AC-1 to AC-4, AC-6), the unit test in `crates/reader/src/aggs/bucket/ip_keys.rs` (AC-5), and `crates/reader/src/aggs/metric/ordinal_values_tests.rs` (AC-6, across four segments).

## S3 request budget

None: the aggregation reads the doc values of segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

A key is 32 bytes of hex where a keyword's would be its own length, within the keyword `terms`' existing reservation per kept bucket. Marking copies the request's aggregations once, only when one reads an `ip` field. A `value_count` opens the field's ordinal column once a segment (no terms dictionary) and reads one ordinal per value, with a buffer as large as one document's values; it holds no state beyond its count. It reads document by document, without the window prefetch a numeric column takes.

## Switch

None: the aggregations were refused before.

## Risks

No answer was recorded from Java for this type; the order and text follow `BytesRef` order and `toAddrString`.
