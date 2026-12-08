# 0195: k-NN `mode` and `compression_level` are accepted and served at full precision

Status: accepted (three independent reviews, 2026-12-08)

## Context

Stock `knn_vector` takes `mode` (`in_memory`, `on_disk`) and `compression_level` (`1x` to `32x`), which choose a quantizer so a graph needs less RAM. The node refused both as unsupported, on an earlier rule that a parameter is never read and ignored. The recording `fixtures/stock-plugins/knn-modes.json` (stock 3.10.0, two identical runs) shows what a client can see:

- The mapping echoes the parameters as written; nothing is rewritten (no derived method).
- `3x`, `mode: bogus` and `mode` on a byte vector are 400s with fixed messages.
- Default top-k, `rescore: {oversample_factor}`, radial and `ef_search` searches over `on_disk`, `8x` and `16x` indexes return exact scores and the same hits, because stock rescores the quantized first pass. `2x` matches within 1e-4.
- Only `rescore: false` shows quantized scores and a different order.

The node keeps vectors in segment files read through the page cache, not in RAM, so the memory a quantizer saves is not spent here.

## Decision

- Accept the parameters, validate them with stock's messages, echo them as written, and search at full precision. No quantizer is built and no setting is added: nothing new executes, so there is no p99, request or recall effect to measure (two of three reviews; the third wanted a kill switch, which would let two clusters answer one mapping differently).
- Visible differences, documented in `docs/compatibility.md`: `rescore: false` returns exact scores; no RAM is saved.
- A shape the recording does not show (a model, a non-float vector, an explicit encoder, another letter case) stays refused as unsupported.

## Alternatives rejected

- Keep refusing: breaks every client or template that sets `on_disk` or `16x`, for no gain.
- Accept only `in_memory` and `1x`: still breaks the common values.
- Real quantization: a second quantized copy per segment, more S3 bytes and a rescore path, to save RAM the node does not use. Revisit only with a measured need.
