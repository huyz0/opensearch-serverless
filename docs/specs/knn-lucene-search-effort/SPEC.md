# Apply Lucene HNSW query effort

Stock OpenSearch k-NN 3.10.0.0 passes the larger of the requested `k` and
`ef_search` to the Lucene graph search. It merges the leaf hits to the
requested `k` (or the requested number of parents for a nested query).
Apply that rule to native Lucene fields with an explicit query or index effort.

## Acceptance criteria

- AC-1: For a Lucene HNSW top-k query, use the larger of `k` and
  `method_parameters.ef_search` to find candidates while returning at most
  `k` hits or matching parents. A test on a graph where the wider beam
  improves recall fails before the change.
- AC-2: An effective effort below `k`, or absent at both the query and index level,
  uses the existing beam.
  Byte vectors, in-graph filters, and nested expansion retain their hit
  limits and query behavior. Historical Faiss and model-backed fields keep
  their current effort handling. Radial Lucene still rejects `ef_search`.
- AC-3: Bound candidate memory by the documents in each opened segment and
  reserve the additional scratch under the existing request budget before
  starting the search. Include the executable k-NN subqueries of a hybrid
  search, the initial scroll count, and by-query operations. A request
  over budget returns the existing circuit-breaker error.
- AC-4: In a cache-fitting emulator fixture, compare cold metered operations
  and bytes at the same cache state. Assert zero requests and transferred
  bytes on warm repeats. A widened search whose vector inputs exceed the
  pager budget returns 429 before ANN traversal and issues no vector reads
  after the normal shard open.
- AC-5: Accept and persist `index.knn.algo_param.ef_search` at create and
  update. An opened Lucene shard uses the confirmed index effort when the
  query omits effort. A request's explicit value overrides it. Admission
  reserves for the same captured effort that the search executes. A scroll
  captures the effort from its first frozen shard for its count and every page.
  An existing version-1 scroll keeps the original `k` beam even when its
  query body names an effort or the current index settings name one.
- AC-6: Live searches reuse their planned descriptor or the index cache's
  confirmed settings. A warm confirmation makes no S3 request. A changed
  index costs at most one stripe read and one descriptor read on the next
  confirmation, with no periodic reads of idle indexes.

## S3 request budget

A widened query holds the vector ranges and lazy metadata of the legacy
ANN fields it reaches. Each segment with intact vector routing needs one
metered prefetch batch, coalesced across segments by the pager. A segment
whose named instance is absent or lacks the field can use one additional
batch for the existing reader fallback. Native IVF and Disk HNSW use their
own batch and staging admission. The hold lasts until the search ends.
Search adds no PUT or LIST. The [vector warm contract](../reader-vector-warm/SPEC.md)
still applies to searches using the existing beam.

## Switch

A query or index `ef_search` above `k` requests the wider beam. Without
either setting, the beam remains `k`.

## Risks

The wider beam can use more heap and CPU. The reservation must cover
candidate collections held across segments, including nested results.
The pinned stock query factory takes an explicit query effort first, then
`index.knn.algo_param.ef_search`, then the creation-version default (100
for new indexes, 512 before 2.12). Serverless retains the `k` default. Query-level rescoring is available on
[plain Lucene float HNSW](../knn-lucene-rescore/SPEC.md). Encoded vector
rescoring remains outside that contract. Settings updates become visible within the
descriptor confirmation window. With confirmations disabled, searches
without a planned descriptor use the open shard's settings. [Stock effort resolution](https://github.com/opensearch-project/k-NN/blob/3.10.0.0/src/main/java/org/opensearch/knn/index/util/IndexHyperParametersUtil.java)
