# Spec: `knn_vector` with `data_type: binary`

Compat report K-3. A `binary` field answered 501. The behaviour below was recorded from the stock 3.10.0 k-NN plugin (`fixtures/compat/knn-options/knn-binary.json`), and lucene-rust implements the Hamming HNSW format (`KnnVectorsFormat::hnsw_hamming`).

## Decision

Reviews (2026-12-05) said build, once stock behaviour was recorded. A binary field is stored as Lucene HNSW over byte vectors of `dimension / 8` components, scored by Hamming distance, whichever engine the mapping names: the stock default without a method is Faiss, and an explicit Faiss `hnsw` is accepted for binary only, because its graph is read back identically (the refusal of new Faiss `hnsw` fields stays for float vectors). `mode` and `compression_level` stay refused. Radial search is refused as stock refuses it.

## Acceptance criteria

- AC-1: a `binary` field takes only the `hamming` space (any other is `Space type [l2] is not supported with [binary] data type`) and a dimension that is a multiple of 8 (`Validation Failed: 1: Dimension should be multiply of 8 for binary vector data type;`); its mapping echoes `data_type: BINARY` and the method as written.
- AC-2: a binary vector is an array of `dimension / 8` byte integers; a wrong length, a fraction or a value outside -128..127 is refused with the plugin's messages and a base64 string is decoded as the bytes.
- AC-3: a `knn` query scores by Hamming distance as `1 / (1 + bits)`, with the recorded ranking, over Lucene and Faiss mappings alike.
- AC-4: a query vector of the wrong length (counted in bits), a fraction or an out-of-range value is a 400 worded for `[binary]`; `max_distance` and `min_score` are a 400 `unsupported_operation_exception`.

## Cost

No request of its own. A binary vector is one bit a dimension in the segment.

## Not covered

Quantization (`mode`, `compression_level`), radial search, filters and `rescore` over a binary field, and a Java read-back fixture.
