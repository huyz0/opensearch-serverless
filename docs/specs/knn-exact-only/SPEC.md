# Exact-only k-NN vectors

OpenSearch 3.10.0 with k-NN 3.10.0.0 accepts dimension-only float vectors at
`index.knn=false`. It stores binary doc values and exposes them to the
`knn_score` script. This supports migrating exact-score workloads with no
ANN graph build or graph storage. Byte, binary and half-float vectors are
held the same way, each encoded as the plugin encodes its `data_type`
([stock-index-schema](../stock-index-schema/SPEC.md) AC-8). The stock requests and normalized responses
are in the [create replay](../../../fixtures/stock-plugins/exact-only-recording.json) and [mapping update replay](../../../fixtures/stock-plugins/exact-only-update-recording.json).

## Acceptance criteria

- AC-1: Index creation and mapping updates use the effective index setting.
  At `index.knn=false`, accept dimension-only float vectors and expose
  `doc_values: true` through mapping reads, including when the request sets
  `doc_values: false`. Reject an explicit ANN method
  or model at both entry points.
- AC-2: Write vectors in Lucene binary doc values using stock big-endian
  float serialization. Resolve the storage and search mode from the stored
  index setting. ANN mappings can also report `doc_values: true`, so the
  mapping flag alone cannot select the mode. Writers preserve the values
  across reindex, refresh, restart and merge. The segment has no ANN graph
  for this field. With the tail overlay enabled, refreshed exact-only writes
  and deletes are visible through the overlay without an extra publication.
  A shard with any ANN fields still publishes pending changes before it acknowledges refresh.
- AC-3: ANN queries on the field return HTTP 400 with the stock reason.
  The exact `knn_score` script runs over the matching live documents,
  gives a score of zero to documents without a vector, and replays the
  stock ranking and scores.
  Exercise filtered and unfiltered scoring and the supported float
  distance spaces (`l2`, `l1`, `linf`, `cosinesimil`, and `innerproduct`).
- AC-4: The scoring scan and result collection reserve bounded scratch
  before use. Exact scoring reads doc values through the existing
  segment cache. A sparse filter over a multi-page Linux segment cannot
  trigger a data-dependent chain of vector reads. Prepare fixed-width
  values and sparse document indexes before scoring a leaf that needs
  values. Unscored searches and empty filters do not stage vector values.
  A scoring cursor holds its staged inputs until it finishes. Idle inputs
  can be evicted when another range needs the quota.
  Report quota refusal as HTTP 429. Compare cold scoring
  against a lexical query and meter warm scoring and reindex for the same
  workload. Mapping updates reuse the descriptor already resolved
  for compare-and-swap.

## S3 request budget

Use the same descriptor, write log, and immutable segment upload path.
An exact scan may read vector bytes from S3 on a cold cache. Measure
request counts and bytes from the shared meter. The mapping work adds
zero descriptor requests. Add no LIST, per-vector object, periodic I/O,
or upload beyond the standard segment publication.

## Existing indices

The stock replay also shows that omitting `index.knn` creates an
exact-only field. Serverless has historically defaulted to ANN. This
change targets indices explicitly set to false. Changing the omission
default separately requires a migration decision because existing
indices without the setting already contain ANN data.

[ADR 0039](../../adr/0039-knn-vectors-in-the-segment.md) describes the
segment compatibility and object publication rules this follows.
