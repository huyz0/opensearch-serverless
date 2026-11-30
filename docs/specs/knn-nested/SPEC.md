# The `knn` query over a nested `knn_vector` field

## Serves

Native k-NN port: nested fields and `expand_nested_docs` on the Lucene engine, recorded from stock 3.10.0 in `fixtures/compat/knn-options/knn-lucene-nested.json`. Follows [knn-query](../knn-query/SPEC.md) and [knn-plugin-api](../knn-plugin-api/SPEC.md) (AC-27).

## Change

- Mapping: a `knn_vector` under a `nested` object is accepted (it was refused as unsupported). `Mapping::nested_knn_fields` lists them.
- Writing: each nested child document carries its vectors. `_source` is stored with each nested vector masked to `1` in every object of the arrays on its path, and the segment lists those fields under `nested_derived_vector_fields` (the plugin's attribute; the engine reads them back into `_source`).
- Query, inside a `nested` query over the field's parent: top-k returns the best child of each of the best `k` parents (diversified). With `expand_nested_docs: true` every child of those parents with a vector is returned scored exactly, so the `nested` score mode combines all of them. `min_score` and `max_distance` match children above the threshold, as for a flat field. A `filter` is a query over the parent documents, mapped to their children (the recording: a filter on a child field matches nothing).
- Top level, outside a `nested` query: the query runs as for a flat field and its child hits are removed by the nested skip, so a nested field matches nothing; `expand_nested_docs: true` fails with the recorded "only supported with a nested field" message.
- The refusal of every `knn` query on an index with nested objects is lifted; `knn` is also reached through `nested` for `inner_hits`.
- Not recorded, so decided by analogy: `filter` without `expand_nested_docs`, and a radial query without it, behave as with it.

## Acceptance criteria

- AC-1: the nine recorded steps of `knn-lucene-nested.json` replay with the stock ids, scores, `inner_hits` and errors.
- AC-2: a nested vector is masked in `_source` in each object of an array, a single object, with a root vector, and a document with no nested vector is not an error.
- AC-3: a `knn_vector` under a nested object parses and is listed by `nested_knn_fields`.

## S3 request budget

Unchanged: a nested search reads the same vector files; a radial query only reads the `nested` path and opens nothing extra.

## Switch

None: a new combination that was refused; the index it needs is behind `serverless.knn.enabled` and `serverless.nested.enabled`.

## Risks

Unrecorded combinations (above); nested in nested `knn_vector`; a Java reader of a Rust-written nested segment is not run here.
