# 0127: Byte k-NN vectors are stored as Lucene byte vectors

**Status:** Accepted after three independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice.

## Context

`knn_vector` with `data_type: byte` was refused with 501. Segments are a format shared with the Java shell, which reads a byte-mapped field as `VectorEncoding.Byte`.

## Decision

1. A byte field is indexed as a Lucene byte vector (`VectorEncoding.Byte` in the field info, `KnnByteVectorField`), searched with `KnnTarget::Byte`; components must be whole numbers within -128..127 at index and at query time.
2. Storing byte values through the float path was rejected by all three reviewers: it writes a format a Java reader mis-reads and holds four times the bytes.
3. Two of three reviewers chose to build the real path now (lucene-rust already writes, merges and searches bytes); one to keep the 501 until demand. The majority stands.
4. `binary` and `half_float` stay refused; a byte field with a `model_id` or as a training source is refused.

## Consequences

The segment's field info and vector blob change for byte fields only; float fields are untouched. A byte vector is a quarter of a float one, so a byte field reads fewer bytes per hop. No request of its own.
