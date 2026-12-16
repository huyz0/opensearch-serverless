# IVF fields take a quantizer parameter

## Serves

[native-ann](../native-ann/SPEC.md) (ADR 0135). A native `ivf` field is written with 1-bit BBQ codes and nothing in the mapping changes that, though lucene-rust holds extended RaBitQ at 2 to 8 bits (`erq2`..`erq8`), OSQ at 2, 4 and 7 bits, and `auto` (a per-segment pick). `disk_hnsw` already takes `parameters.quantizer` (`bbq`, `nibble`, `int7`; AC-12) after 1-bit codes recalled badly on clustered vectors. IVF may share that weakness; the first job is to measure, the second to expose the choice.

## Change

1. A measurement (no code under test changes). Recall@10 and write time in lucene-rust's IVF bench, for each quantizer, on clustered and low-rank synthetic vectors at 32, 128 and 768 dimensions, at 100,000 vectors (so `auto` engages), with the calibrated depth and with a fixed probe and rerank, over three seeds. Cold and warm GETs and bytes in this repo through the S3 emulator (1,536 hash vectors only; the codes and rerank shares come from the library run). Everything provisional.
2. `engine: extended, name: ivf` takes `parameters.quantizer` through its own name-to-wire table (not disk_hnsw's, whose unknown value maps to `nibble`): `bbq` 0 (default), `osq4` 2, `erq2` 4, `erq3` 5, `erq4` 6, `auto` 12. It is refused together with a `model`.  Any other value or parameter is refused as today's mappings are. The choice persists in the mapping, and a segment records its own quantizer, so old segments keep reading and merges re-encode (as AC-12). The reader and the open-cost charges need no change (they read the file's recorded quantizer).
3. The default stays `bbq`. Two independent reviews of the measurement agreed: erq4 is better, but the rule's bar (no downside measured: write p99, bytes at higher dimensions, real data) is not met (no 768-dimension or real-embedding run, code bytes 2.2x at 128 dimensions, no write p99), so the choice is an opt-in mapping parameter with erq4 as the recommended value. A later change of the default needs those runs and an ADR amendment.

## Acceptance criteria

- AC-1: the measurement is recorded in VERIFIED.md: per quantizer and dimension, recall@10, GETs and bytes of a cold top-10 search, write time and code bytes per vector.
- AC-2: `parameters.quantizer` of `bbq`, `erq2`, `erq3`, `erq4`, `osq4` and `auto` creates a field, writes, reopens and searches it, and the segment's recorded quantizer is the one named; an unknown value, a non-string value, or any other parameter on `ivf` is refused with the mapping error disk_hnsw uses.
- AC-3: the mapping echoes the quantizer back, and a mapping without it is unchanged (still wire 0).
- AC-4: the top hit of an `erq4`, `osq4` and `auto` field querying a stored vector is that document (exactly reranked); their recall@10 at the calibrated depth is at least `bbq`'s minus 0.01 in every measured cell. The default stays `bbq`.
- AC-5: the cold and warm GET counts of a top-k search over an `erq4` or `auto` field are equal to a `bbq` field's, and their bytes read are reported with the code and rerank shares.
- AC-6: the quantizer survives a node restart (a cold node searches every quantizer). NOT built in this change, stated so it is not assumed: native-ann AC-8, AC-9 and AC-11 re-run for non-default quantizers, a mixed-quantizer merge test in this repo, and a per-quantizer check of the open-index charge; the library tests cover merges (`merge_field` re-encodes every source) and `auto`'s pick.

## S3 request budget

No new request. Codes grow with the bit width (`erq4` is about 4x the code bytes of `bbq`, held in the postings file read by the same one ranged read per probed cluster), so bytes read rise and the rerank read can fall; AC-1 and AC-5 report both.

## Switch

The quantizer is a per-field mapping parameter, the same shape as `disk_hnsw`'s. The default stays `bbq` unless AC-4's threshold is met.

## Risks

`auto` picks per segment from a sample, so recall varies by segment size; segments below the sampling floor use its first candidate. Write time rises with bits.
