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
