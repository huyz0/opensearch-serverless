# Lucene HNSW rescore

OpenSearch 3.10.0 computes a wider first pass when a top-k query asks to rescore. The Rust reader can use the same first-pass breadth on explicit plain Lucene float HNSW. These candidates already carry full-precision vector scores, so the existing final-k reduction preserves the rescored ordering.

## Acceptance criteria

- AC-1: On a qualified field, `rescore: true` applies the stock dimension-based factor. An empty object uses factor 1. An explicit object supplies its own factor. The first pass is `ceil(k * factor)`, clamped to 100–10,000 and combined with the existing effective `ef_search` by taking the maximum. Final hits and nested parent count retain the requested `k`.
- AC-2: Admission and the ANN pager use the actual first-pass width before traversal. A warm repeat makes zero object-store requests, and insufficient request capacity returns 429 before traversal.
- AC-3: Absent and false retain the existing candidate width. Previously parked scrolls retain legacy behavior. Specialized native ANN retains its existing validation. Encoded, model-backed, and legacy mapping options retain their existing handling.
