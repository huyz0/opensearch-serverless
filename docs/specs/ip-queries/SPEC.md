# ip field: queries and fetching

## Serves

Searches over an `ip` field, which the reader refused until now: the `term`, `match`, `terms`, `range` and `exists` queries, CIDR blocks in `term` and `terms`, and the field's values in `fields` and `docvalue_fields`. Logs and security dashboards filter on client and source addresses this way. Sorting and aggregating on the field (`terms`, `cardinality`, `ip_range`) are the next slice and stay refused as not supported by this node yet.

## Change

`oss-reader` ports `IpFieldMapper.IpFieldType` at 3.10.0:

- `termQuery`: an address read by `InetAddresses.forString` is an exact point query; text with a `/` is `InetAddresses.parseCidr` then `InetAddressPoint.newPrefixQuery`, the bits after the prefix cleared for the lower corner and set for the upper, an IPv4 prefix counted on its four bytes. `match` on the field is the term query.
- `termsQuery`: the addresses are one exact query or one point-set query, the blocks one range or a constant-scored union of ranges (stock's `MultiRangeQuery` scores a match once), and both together a constant-scored union.
- `rangeQuery`: an open end is `::` or the last address; an excluded bound is `nextUp` or `nextDown`, and matches nothing past the last or before the first address.
- Each refusal carries stock's message and type: "'x' is not an IP string literal.", "Expected [ip/prefix] but was [x]", "Illegal prefix length [n] in [x]. Must be 0-32 for IPv4 ranges, 0-128 for IPv6 ranges", the IPv6-mapped CIDR refusal, and `number_format_exception` for a prefix that is not a number.
- `fields` reads the source value through `forString` and writes `toAddrString`; a `format` is refused as stock refuses it. `docvalue_fields` writes the sorted-set bytes as `DocValueFormat.IP` does.

Stock wraps each point query in an `IndexOrDocValuesQuery`; the reader runs the point query alone, which matches the same documents.

## Acceptance criteria

- AC-1: `term` and `match` find an address by its IPv4, IPv4-mapped or IPv6 text, and `term` with a CIDR block finds the addresses inside it, IPv4 and IPv6, `/0` included.
- AC-2: `terms` over addresses, blocks and both finds their union, a duplicate counted once.
- AC-3: `range` honours open, inclusive and exclusive bounds, carrying across bytes, and matches nothing past the first or last address.
- AC-4: `fields` and `docvalue_fields` write an address as `toAddrString` writes it, and a `fields` format is refused with stock's message.
- AC-5: a malformed address, a bad prefix length, a malformed or non-numeric prefix and a CIDR on an IPv6-mapped text are refused with stock's messages; sorting and aggregating on the field are refused as not supported yet.

## Test plan

`crates/reader/src/ip_query_tests.rs` (the corners each query builds) and `crates/node/tests/server/boot_ip_search.rs` (a booted node writes and searches an `ip` field).

## S3 request budget

None: the queries read the point tree, doc values and source of segments a search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

A query holds 32 bytes a range and 16 bytes an address of the request, bounded by the body's recording and `index.max_terms_count`. Matching is a point-tree walk, as for a numeric field.

## Switch

None: the field was refused before, and no other field's query changes.

## Risks

No answer was recorded from Java for this type; the corners follow Lucene's `InetAddressPoint` definitions, checked byte for byte in the unit tests.
