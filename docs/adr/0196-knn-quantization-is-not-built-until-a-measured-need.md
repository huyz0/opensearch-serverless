# 0196: k-NN quantization is not built until a measured need

Status: accepted (two independent reviews, 2026-12-08, same pick)

## Context

[ADR 0195](0195-knn-mode-and-compression-level-are-accepted-at-full-precision.md) accepts `mode` and `compression_level` and serves full precision. The question was whether to build real quantization now, behind a setting. Stock rescores the quantized first pass, so default, oversample, radial and `ef_search` searches already answer as stock does; only `rescore: false` differs. The pinned lucene-rust has `HnswScalarQuantized`, `ScalarQuantized` and the quantizers of `lucene-vector-quant` ([ADR 0086](0086-knn-engines-and-models-are-native.md)). Vectors are read through the page cache, and `docs/knn-measurements.md` has no measurement of an index larger than the cache.

## Decision

- Build nothing now. Both reviews chose to keep ADR 0195's behaviour, and neither found a client-visible gain or a measured need.
- Quantizing only at scoring time to match `rescore: false` is rejected: it reads and quantizes raw vectors per candidate, saves no RAM or S3 bytes, and cannot match stock's order without its exact quantizer.
- Trigger to revisit: an index whose vector working set exceeds the page cache, with cold-search p99 or S3 bytes measured as the problem.

## If it is built

- A persisted cluster setting, default off, with a per-index override, so the many small tenants pay nothing.
- A quantized copy beside the raw vectors in the same segment blob: one PUT as before, about +25% bytes for 8-bit and about +3% for 32x. Raw vectors stay for rescoring, merge and `_source`.
- Rescoring `k x oversample` raw vectors is a data-dependent read after the first pass, so it is a fourth round outside the three-round budget and needs its own request-budget row, as the opt-in rerank in [ADR 0087](0087-knn-ivf-and-pq-search-from-a-shared-model.md) has. Reserve the buffer before reading.
- Merge requantizes; a segment without the copy falls back to full precision per segment; format files must stay readable by the Java shell ([ADR 0039](0039-knn-vectors-in-the-segment.md)).
- Measure before any default changes: recall at 10 and 100 against exact and full precision on clustered and uniform data; cold and warm p50 and p99 with data larger than the cache; ranged reads per query on RustFS; resident and page-cache footprint; flush and merge peak memory; bytes per segment; a new stock recording of `rescore: false` scores. Emulator numbers are provisional.
