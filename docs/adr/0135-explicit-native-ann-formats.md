# Expose explicit native ANN methods

**Status:** Proposed

## Context

The pinned lucene-rust revision can write and read segment-trained IVF and Disk HNSW. Serverless needs an explicit mapping contract for each layout and evidence of the requests and bytes they use on object storage.

## Decision

Use `engine: extended` with `name: ivf` or `name: disk_hnsw`. Write the codec files inside the existing segment blob. The initial contract serves plain float L2 top-k with the codec defaults. Existing index mappings and defaults keep their formats.

Native IVF keeps the codec's separation of routing, postings and vector reads. Disk HNSW resolves file spans from the immutable segment at open. The first ANN query stages its code and node files into local storage under a finite node quota. Searches of the same segment share that backing. If the graph returns too few live hits, the reader can score the local float L2 node records exactly. All object reads use the existing metered path.

The writer reserves pending documents and their future flush scratch from the node's write buffer pool before accepting each block. Refresh reuses that reservation. Define indexed fields in the creation mapping so every WAL record has passed the replay ceiling. The WAL stores source and takeover uses the latest descriptor, so the same merge rule refuses explicit mapping changes and automatic field growth. Adding a mapping for previously ignored values could otherwise exceed the ceiling on replay. Adopt a native layout or change its mapping by reindexing into a destination with the desired mapping. Native merges reserve memory against the physical size and maximum document count of each selected group before opening its inputs.

## Consequences

Segment-trained IVF needs no extra model object. Its routing metadata repeats per segment. Disk HNSW duplicates vectors in its node records. On a reader with an empty cache, staging can transfer more bytes up front and uses space until the shard closes. Traversal then reads the graph locally. Qualify both formats with indices larger than the cache and measure peak reserved memory, transferred bytes and S3 request depth.

## Amendment (2026-12-08): spaces, filters and `rescore`

- `cosinesimil` and `innerproduct` are served beside `l2`, and a `knn` `filter` is served; both answer as a Lucene HNSW field does (tests in `boot_native_ann_cost/spaces_filters.rs`).
- `rescore` is accepted and answers a plain top-k query. Both formats score returned hits from the full-precision vector (ivf's rerank, disk_hnsw's node records), so it changes nothing; `oversample_factor` is likewise inert. Accept-and-serve, as ADR 0195 does for `mode`. Two of three independent reviews accepted; the one that dissented had not traced the scoring path, which the tie-break did.
- Radial queries are served. Two independent reviews found the engine's radial leaf never touched the native index (a raw-vector scan for ivf, the stock graph for disk_hnsw), so it was refused first; lucene-rust now grows a top-k search until a round finds no new hit under the threshold, and fails past 100,000 hits in a segment. Measured at 30,000 vectors: the same GETs as top-k, full recall on ivf and disk_hnsw at 1,000 hits.
- `method_parameters` are served on top-k queries: `nprobes` for ivf and `ef_search` for disk_hnsw reach the native search (1 to 10,000); the other name is an unknown parameter, and radial with parameters stays refused. Nested top-k over an ivf field is served (the IVF search ranks the best child of each parent); nested disk_hnsw, radial over a nested field, `expand_nested_docs` and `script_space` stay refused: Disk HNSW's walk has no parent diversification and the other shapes are unchecked.

## Amendment (2026-12-08): disk_hnsw code quantizer

New `disk_hnsw` fields rank graph candidates by 4-bit codes, not 1-bit: on clustered vectors 1-bit codes found 15 to 20 percent of the exact top 10 at a candidate list of 10 where Lucene HNSW found 43 percent and 4-bit codes 35 to 46 percent, at 32, 128 and 768 dimensions (VERIFIED, AC-12). Two independent reviews agreed on 4-bit as the default with the choice kept in the mapping (`parameters.quantizer`: `nibble` or `bbq`), because the downside is measured: codes four times larger in memory. Mappings that name nothing now build 4-bit codes for new segments; each segment records its own quantizer, so older segments still read, and a merge re-encodes from the stored vectors. Not decided: a node-wide default setting, and the same question for ivf's 1-bit default.

Addendum (same day): `quantizer: int7` is a third value (7-bit OSQ codes, wire 3, already readable, so no format change). The dense one-dimensional hash vectors of the cost test rank badly even with 7-bit OSQ codes, but vectors of low intrinsic dimension embedded in 32 or 128 dimensions lose recall with 4-bit codes (.53 to .90 at a candidate list of 10, against .99 for Lucene HNSW) and 7-bit codes recover it (.90 to .98). Two independent reviews split: one wanted a new scalar int7 wire number, the other wanted measurement on non-synthetic data first and said the existing 7-bit OSQ codes would do if they worked. The measurement above settled it in favour of wire 3 as an opt-in; the default stays 4-bit because clustered data shows no gain and 7-bit codes double resident code memory. A separate scalar int7 quantizer (wire 15) was not built.


## Amendment (2026-12-08): ivf code quantizer

`ivf` fields take `parameters.quantizer`: `bbq` (the default, unchanged), `osq4`, `erq2`, `erq3`, `erq4` (extended RaBitQ at 2 to 4 bits) or `auto` ([spec](../specs/ivf-quantizer/SPEC.md)). The default stays 1-bit BBQ. Measured in-process at 32 and 128 dimensions (provisional): on low-rank vectors 1-bit codes recall .64 at the calibrated depth against .78 to .94 for 4-bit codes, and on clustered vectors every quantizer is within .02 but 1-bit reranks about 107 vectors where `erq4` reranks 15; `erq4` codes are 15 percent larger at 32 dimensions and 2.2 times larger at 128. Two independent reviews agreed the rule's bar for a new default (no measured downside, including write p99, bytes at higher dimensions, real embeddings) is not met, so `erq4` is the recommended opt-in and a default change waits for 768-dimension and real-data runs. A cold search of a 1,536-vector index makes the same GETs for every quantizer. `auto` is not recommended: below 10,000 vectors a segment takes its first candidate, and it landed below `erq4` on low-rank data.
