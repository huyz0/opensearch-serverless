# Spec: `knn_vector` with `data_type: half_float`

Compat report K-2. A `half_float` field answered 501 `knn_vector data_type [half_float]`. The OpenSearch k-NN plugin stores such vectors in `KNN1040HnswHalfFloatVectorsFormat` (half floats, two bytes a component), and lucene-rust implements that format (`KnnVectorsFormat::hnsw_half_float`, with `f32_to_f16` matching Java's `Float.floatToFloat16`).

## Decision

Three independent reviews (2026-12-07): two said build, one said refuse on a claim that no half-float codec exists in lucene-rust; the tie-break read lucene-rust and found it (`vectors.rs`, `per_field_knn_vectors.rs`, `tests/knn_half_float.rs`), so the majority stands. Storing float32 under a `half_float` mapping stays refused, as for byte vectors ([ADR 0127](../../adr/0127-byte-knn-vectors-are-stored-as-lucene-byte-vectors.md)): the shared blob would not match what a Java reader of that mapping expects.

## Acceptance criteria

- AC-1: a `knn_vector` mapped `data_type: half_float` over the Lucene engine (with or without a `method`) is accepted; the mapping echoes `data_type` as `HALF_FLOAT` (the form byte echoes `BYTE`; not recorded from stock, so provisional).
- AC-2: its vectors are written in the plugin's half-float format: a component is rounded to half precision, and a `knn` query scores the stored values (1000.3 reads back as 1000.5).
- AC-3: a component outside -65504..65504 is refused with the plugin's FP16-range message when written, and a query vector outside it is a 400.

## Cost

No request of its own. A half-float vector is half the size of a float one in the segment.

## Not covered

A half-float field with a `model_id` or as a `_train` source, `rescore` over a half-float field, and a recorded stock echo of `data_type`. Scores differ from float by the rounding, which is the plugin's behaviour. A Java read-back fixture is not yet recorded.
