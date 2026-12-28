# ip field: mapping and indexing

## Serves

The `ip` field type, which the writer refused as unsupported. A mapping with an `ip` field, common in logs and security data, can now be created, and its documents indexed as stock indexes them. This is the first slice: queries, sorts and aggregations over the field (`term`, `terms`, `range`, CIDR, `ip_range`) come next, and the reader refuses them as not supported until then.

## Change

`oss-doc` ports `IpFieldMapper` at 3.10.0:

- Parameters, in `getParameters` order: `index`, `doc_values`, `store` (defaults true, true, false), `ignore_malformed`, `null_value` and `meta`. `boost` is dropped with stock's deprecation, and any other parameter is refused as unknown.
- A value is `textOrNull`, else `null_value`, read by `InetAddresses.forString`: IPv4 dotted quads without leading zeroes, IPv6 with one `::`, an embedded IPv4 tail and a scope id. Anything else fails with "'x' is not an IP string literal.", or under `ignore_malformed` adds the field to `_ignored`.
- The address is `InetAddressPoint.encode`'s 16 bytes, an IPv4 address mapped into IPv6. Lucene gets a one-dimension 16-byte point when indexed, a sorted-set doc value of the same bytes with doc values, and the bytes stored when `store` is set. `_field_names` gets the field when it has no doc values, as stock adds it.
- `oss_doc::ip::format` writes 16 bytes back as `InetAddresses.toAddrString` does, for the reader's slice.

The fast ingest path leaves an `ip` field to the complete path, as it does a `geo_point`.

## Acceptance criteria

- AC-1: an IPv4 address is its 16 mapped bytes; an IPv6 address and an IPv4-mapped IPv6 text give their bytes; a null takes `null_value`.
- AC-2: text that is not an address fails with stock's wrapping and message; under `ignore_malformed` it is ignored and listed in `_ignored`.
- AC-3: the field holds a 1-dimension, 16-byte point and sorted-set doc values of the bytes; a field without index or doc values holds neither.
- AC-4: the mapping reads and writes the `ip` parameters, and refuses an unknown one.
- AC-5: the parser accepts and refuses the texts `InetAddresses` accepts and refuses, and writes IPv6 with its longest zero run compressed.

## Test plan

`crates/doc/tests/it/ip.rs` (AC-1 to AC-4) and `crates/doc/src/ip_tests.rs` (AC-5).

## S3 request budget

None: a field's bytes go into the segment the document already writes. LIST 0, HEAD 0, PUT 0, GET 0.

## Memory and CPU

16 bytes for each value in the point, the doc value and, when stored, the stored field. Parsing an address is linear in its text.

## Switch

None: the type was refused before, and a mapping without it is unchanged.

## Risks

No segment was recorded from Java for this type. The encoding is Lucene's definition, and the reader's slice will check it against stock's query answers.
