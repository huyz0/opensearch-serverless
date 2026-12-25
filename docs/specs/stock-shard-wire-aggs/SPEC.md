# Stock shard wire: aggregation results

## Serves

Phase 2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust node in a stock cluster answers a Java coordinator's query phase with the aggregation results the Rust reader computes, and reads the ones Java shards send. `QuerySearchResult` (the search shard family, [stock-shard-wire](../stock-shard-wire/SPEC.md), module `search/`) carries them as `InternalAggregations`; this spec covers that one entry point, `oss_stock_wire::aggs::InternalAggregations::{read, write}`, and every result under it.

## Change

Module `crates/stock-wire/src/aggs/` decodes and encodes, at wire 3.10.0 (`WireVersion::SHELL`), `InternalAggregations` (a named-writeable list: writeable name, aggregation name, metadata map, then the result's `doWriteTo`) for these writeable names:

- metrics: `min`, `max`, `sum`, `avg`, `value_count`, `stats`, `extended_stats`, `weighted_avg`, `cardinality` (HyperLogLog++ linear counting and registers), `tdigest_percentiles`, `tdigest_percentile_ranks`, `median_absolute_deviation` (t-digests as the library's bytes behind a length), `geo_centroid`, `geo_bounds`;
- single buckets: `filter`, `global`, `missing`, `nested`, `reverse_nested`, `mapped_sampler`, `unmapped_sampler`; and `filters`;
- terms: `sterms`, `lterms`, `dterms`, `ulterms`, `umterms`, with `BucketOrder` (count, key, sub-aggregation, compound);
- `histogram`, `date_histogram` (with the empty-bucket info, `Rounding` time unit, interval and offset forms, `LongBounds`);
- `range`, `date_range`, `geo_distance`;
- `composite` (keys as generic values, `MissingOrder`);
- `top_hits` (`from`, `size`, the shard's top docs and its hits, through the `search/` module's `TopDocs` and `SearchHits`).

Any other writeable name is refused by name with `Error::Unsupported`.

Not changed: no wiring into `oss-node`, no handler, no reduce. Values are plain data; the reader that answers a stock query phase builds them.

## Acceptance criteria

- AC-1: every result recorded from stock 3.10.0's own classes (`crates/stock-wire/tests/fixtures/aggs-3.10.0.txt`, written by `fixtures/stock-wire/AggsWireRecordings.java` against the 3.10.0 jars, each recording also read back by Java through `SearchModule`'s registry and rewritten to the same bytes) decodes with no bytes left and re-encodes to the same bytes. The set holds every name in `PORTED` at least once, metadata present and absent, the empty list, results nested three levels (terms, date histogram, filter, avg), and `top_hits` by score and by a field sort, the second under a terms bucket, whose from, size, totals, ids, scores and sort decode to the recorded values.
- AC-2: typed values built in Rust (not decoded) encode to the recorded bytes for a metric with metadata, `value_count`, the empty list, `sterms` with a compound order and per-bucket errors, keyed `filters`, `range` with open bounds, `date_histogram` with empty-bucket info and bounds, and `composite` with a missing key and an after key.
- AC-3: a writeable name not ported (`adjacency_matrix`, `scripted_metric`, `hdr_percentiles`, a plugin's) is refused with `Error::Unsupported` naming it; so are an unknown bucket order id, rounding id, nested offset rounding and missing-order ordinal. Metadata that is not a map, a HyperLogLog precision outside 4 to 18, a date time unit outside 1 to 8 and an interval that is not positive are wire errors.
- AC-4: every proper prefix of every recording is an error, and every change of 0x01, 0x80 or 0xFF to any of the first 64 bytes decodes to a value or an error, never a panic. More than 32 nested levels of results (the top-level list counted) are refused, and the hits of a `top_hits` share that budget with the results above them (a hit at the deepest list may not hold inner hits), so the deepest decode fits the transport's 256 KiB channel stack in an optimised build; counts larger than the bytes left are refused before anything is allocated for them, and at most 16 items a list are reserved up front, so results nested to the bound hold memory in proportion to the input (under 4 bytes a byte of a 1 MiB input that declares the most results each level allows), not to the counts declared.
- AC-5: values Java cannot have written are refused on encode, not written: empty-bucket info that does not match `min_doc_count == 0`, registers whose length is not `1 << precision`, a linear-counting sketch outside precision 4 to 18, a composite with formats unmatched to its sources, metadata that is not a map, a time unit outside 1 to 8 or an interval that is not positive, and results nested past the read bound.
- AC-6: `scripts/check-port-map.py`, `scripts/check-layering.py`, `scripts/check-crate-layout.py` and `scripts/check-module-size.py` pass, every source file under 500 lines.
- AC-7: fields of one type that sit side by side (stats, extended stats, weighted avg, geo centroid, geo bounds, histogram empty-bucket info, avg) decode to the values the recorder passed, so a swap in both reader and writer fails.

## Test plan

- AC-1, AC-2, AC-4: `crates/stock-wire/tests/aggs.rs` replays the recordings, builds the typed values, and loops prefixes and flips.
- AC-3, AC-5, AC-4 (depth): unit tests in `crates/stock-wire/src/aggs/tests.rs` and `order.rs`.
- AC-6: `scripts/tree-checks.sh`.
- AC-7: `crates/stock-wire/tests/aggs.rs` checks the decoded fields against the values the recorder passed.

## S3 request budget

Unchanged. The module makes no store request and is not compiled into a serverless node.

## Switch

None: nothing calls the codecs yet. `oss-node` depends on the crate only under its `stock` feature, off by default (ADR 0218, section 6).

## Risks

- **A field order or version gate read wrong.** The recordings come from the 3.10.0 jars, and Java reads each back through its own registry, so a wrong order between fields of different types fails AC-1. Two fields of one type swapped in both reader and writer would still round-trip; AC-2's typed values and the decoded-field tests pin those to the values the recorder passed.
- **Digests kept as bytes.** The t-digest bytes are not parsed here; a reader merging them parses `MergingDigest`'s format, which `TDigestState` pins (t-digest 3.3).
- **Nesting bound.** Stock sets no depth bound on results; 32 levels is far past any request a dashboard builds, and keeps the recursive reader inside a worker's stack.
- **Recording drift.** The fixtures come from Java classes, not a live node; slice G's rig will replay them against one.
