# k-NN: a `knn_vector` with no method

Fresh Faiss HNSW admission in this historical contract is superseded by
[truthful admission](../knn-faiss-hnsw-admission/SPEC.md). New explicit/default
Faiss methods refuse; existing native files/labels and methodless acceptance
retain their separate behavior. Model-backed IVF is unchanged.

## Serves

Stock-client compatibility sweep, gap K-1 (high impact): `{"type":"knn_vector","dimension":N}` is the most common minimal mapping in k-NN tutorials, opensearch-py examples and Dashboards sample data, and it answered 501 `knn_vector [f] without a method`.

## Change

- A `knn_vector` with no `method`, or a `method` with a name and no `engine`, is the plugin's default, Faiss HNSW, and is accepted. It is indexed as Lucene HNSW, as a `faiss` HNSW method already is (ADR 0086), with the method's `space_type`, else the field's top-level `space_type`, else `l2`, and Lucene's default `m` (16) and `ef_construction` (100).
- A method-less field keeps the mapping as written: `GET _mapping` echoes no `method` (the stock recording), and the default is applied where the field is indexed, not written back. A method with no engine is written back as a `faiss` method, as one that names `faiss`.
- Still refused as before: `mode`, `compression_level` (quantization is not indexed), `data_type` other than `float`, `flat`, a null engine, `nmslib`.
- **Differs:** on an index with `index.knn=false` stock indexes a method-less field as doc values and searches it exactly; this node builds the graph for every vector field, so the search is approximate (equal on small data). The node's default for an absent `index.knn` is already `true`, which is stock's behaviour for a method-less field when it is true.

## Acceptance criteria

- AC-1: a mapping with only `dimension` (and optionally a top-level `space_type`) parses; a method with a name and no engine parses; `mode` and `compression_level` stay unsupported; the default still meets the plugin's checks (a `hamming` space is refused).
- AC-2: on a booted node, a dimension-only field with `space_type: innerproduct` is written, found by a `knn` query in inner-product order, and echoed without a `method`.
- AC-3: the graph is built with the method's space, `m` and `ef_construction`, or, with no method, Lucene's defaults (16, 100) in the field's own `space_type`.

## Test plan

`crates/doc/tests/knn_mapping.rs` (AC-1), `crates/doc/tests/knn_graph_spec.rs` (AC-3) and `crates/node/tests/server/boot_knn_default_method.rs` (AC-2, observed red without the space fix: it ranked by L2).

## S3 request budget

None: a mapping parse. Nothing per index or over time.

## Switch

None: it accepts what stock accepts; the shape it newly takes was refused. No measured downside.
