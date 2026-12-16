# Spec: `knn_vector` with `data_type: byte`

Stock indexes `data_type: byte` vectors as Lucene `KnnByteVectorField` (components are whole numbers from -128 to 127). The node refused them with 501 `knn_vector data_type [byte]` (compat report K-2).

## Decision

Three independent reviews ([ADR 0127](../../adr/0127-byte-knn-vectors-are-stored-as-lucene-byte-vectors.md)). All three refused to store byte vectors through the float path: the shared blob would carry `VectorEncoding.Float32` where a Java reader of a byte mapping expects `Byte`, and it would hold four times the bytes. Two of three chose to build the real byte path now (lucene-rust already writes, merges and searches byte vectors end to end); one chose to keep the 501 until demand. The majority stands.

## Acceptance criteria

- AC-1: a `knn_vector` mapped `data_type: byte` over the Lucene engine in `l2`, `innerproduct` or `cosinesimil` is created, indexes documents and answers `knn` queries; the segment's field info records the byte encoding; the mapping echoes `data_type` as `BYTE`, as the recorded stock answer does (`mapping_steps_replay` over `fixtures/compat/knn-options/knn-mappings.json`).
- AC-2: a document component that is not a whole number, or lies outside -128..127, is refused with the plugin's `[data_type] field was set as [byte] in index mapping. But, KNN vector values ...` message.
- AC-3: a `knn` query vector over a byte field is checked the same way and refused 400.
- AC-4: `binary` is served: [knn-binary-vectors](../knn-binary-vectors/SPEC.md); `half_float` too: [knn-half-float](../knn-half-float/SPEC.md).

## Cost

No request of its own. A byte vector is a quarter of a float vector in the segment, so a byte field reads fewer bytes per hop than a float one.

## Not covered

A byte field with a `model_id`, and a byte field as a `_train` source, are refused in code (`oss_doc::lucene::model`, `oss_reader::knn::sample`) with no test of their own yet. Faiss-engine byte vectors keep the Lucene codec like the float ones do. The refusal messages are written from the plugin source as remembered, not recorded against stock; the mapping echo is recorded, the search results are not compared with a recorded stock answer.
