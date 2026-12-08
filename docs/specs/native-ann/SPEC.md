# Native ANN formats

Expose the pinned lucene-rust segment-trained IVF and disk HNSW codecs through explicit `extended` mappings. The contract covers float vectors in `l2`, `cosinesimil` and `innerproduct`, and top-k with an optional `filter`. The existing methods and defaults retain their current behavior.

## Acceptance criteria

- AC-1: Create, write, reopen and search fields using `engine: extended` with `name: ivf` or `name: disk_hnsw`. Persist the selected method and route it to the named native codec.
- AC-2: Refuse unsupported methods, encodings, metrics, tuning, and query shapes before executing native search. `rescore` (`false`, `true` or `{oversample_factor}`) is accepted and answers a plain top-k query: both formats score every returned hit from the full-precision vector, so there is nothing to rescore and `oversample_factor` changes nothing. Radial queries (`min_score`, `max_distance`) are served by a bounded search: lucene-rust grows a top-k search until a round finds no new hit under the threshold, so reads follow the hits returned; more than 100,000 hits in one segment fails the query. Keep existing Lucene and Faiss behavior.
- AC-3: Measure actual metered requests and transferred bytes for synchronous reindex, target refresh, and the first and repeated top-k query on a restarted node. Report the existing Lucene HNSW baseline for the same workload.
- AC-4: Keep segment files in the existing immutable segment blob. Neither format becomes the default. Publish observed costs and host limitations before claiming an S3 advantage.
- AC-5: Under a page-cache budget smaller than the vector files, Disk HNSW completes traversal from locally backed inputs. Its S3 request count scales with transferred ranges and segment count. Increasing the number of graph rounds adds no S3 requests once its inputs have been staged. A lexical-only cold query reads no additional ANN payloads.
- AC-6: Reserve the reader's decoded metadata, traversal scratch and the writer's flush scratch before allocating them. Exercise peak retained and temporary memory in tests for search, reindex and merge.
- AC-7: `ivf` and `disk_hnsw` fields accept `space_type` `l2`, `cosinesimil` and `innerproduct` and return the ids and scores a Lucene HNSW field of the same space returns.
- AC-8: A `knn` `filter` over an `ivf` or `disk_hnsw` field returns the nearest documents that match it, as a Lucene HNSW field does, an empty match included. The filter is an ordinary query and adds no S3 request.
- AC-9: `rescore: true` and `{oversample_factor}`, and radial `min_score` and `max_distance`, over an `ivf` or `disk_hnsw` field return the ids and scores a Lucene HNSW field returns for the same query. A radial search issues the same object-store GETs as a top-k search of the same segment.

Disk HNSW searches require Unix readers with the cluster setting `serverless.page_cache.disk_hnsw_spill_bytes` (read at node start) set to a positive finite quota and a configured page-cache disk tier. The quota is shared across open shards on a node and is additional to `OSS_PAGE_CACHE_BYTES`. The first Disk HNSW query for a segment reserves space for the code and node files together before fetching either payload. The space is released when the segment's reader closes.

The open-index budget charges Disk HNSW's decoded `.dhm` arrays and IVF's decoded `.ivm` router and `.ivv` slot table before opening the shard. The charges use the published file lengths and the smallest IVF field dimension available in the mapping. The reservation stays with the shard while its lazy readers can hold the arrays.

The search request budget charges the largest sequential leaf traversal. Disk HNSW accounts for visited bits and candidate growth due to deletions. IVF accounts for routing and scanning up to all clusters, two posting entries per vector and the calibrated rerank shortlist. Both charges also account for merging leaf hits and retaining each prepared clause's results. The estimate reads segment document counts without opening the ANN inputs.

The writer reserves each pending block and its eventual flush scratch together from the node's write buffer pool before appending the block. A refresh uses the capacity already held by accepted documents. Contention refuses the new write for retry. When a block would exceed the per-batch bound, the writer first flushes the earlier batch locally using its reservation. The single-block ceiling also accounts for the smallest supported writer memory configuration so a change of primary can replay the block. A merge reserves scratch separately using Lucene's selected physical inputs and maximum document count.

Define every indexed field at creation. Native ANN fields belong in `properties`. The index acknowledges no-op mapping updates. It rejects explicit mapping changes and writes that would grow the mapping automatically. Fields ignored by the creation mapping can still be kept in stored source. To adopt a native format or change a mapping, create a destination with the desired mapping and reindex. Takeover parses logged source using the index descriptor, so a mapping change could make previously ignored source values exceed the portable replay ceiling.

Writer scratch and retained segment storage have different lifetimes. The scratch reservation ends at flush, while the writer's in-memory directory keeps the committed files. Qualification of total writer memory on large indexes must account for resident segment files and files kept alive by an in-flight publish snapshot.

[Native ANN format decision](../../adr/0135-explicit-native-ann-formats.md).
