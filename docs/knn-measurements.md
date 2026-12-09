# k-NN measurements: recall, graph-build memory, request count

Provisional: every number is from one 4-core cloud sandbox with the in-process emulator, not a production host. They are relative, not absolute. Vectors are indexed by the shard as a Rust writer indexes them (`m` 16, `ef_construction` 100, the plugin's defaults) and searched by the engine's `knn_top_hits` with the beam equal to `k`, as the `knn` query runs it.

Harnesses (ignored tests, run by hand, never part of `cargo test`):

- `crates/writer/tests/knn_measure.rs`: recall against exact search, ingest memory, search time.
- `crates/reader/tests/it/knn_requests.rs`: object-store requests of an open and a `knn` search.

```text
KNN_N=100000 KNN_DIM=128 KNN_SPACE=l2 KNN_DATA=clustered \
  cargo test -p oss-writer --release --test knn_measure -- --ignored --nocapture
KNN_DOCS=100000 KNN_DIM=128 KNN_SEGMENT=10000 \
  cargo test -p oss-reader --release --test knn_requests -- --ignored --nocapture
```

## Recall against exact search

Exact search ranks every vector by the space's score. Data is 100 Gaussian clusters ("clustered", a stand-in for embeddings) or independent Gaussians ("uniform", the hardest case for a graph). Queries are drawn from the same distribution. Segments are what the shard flushed, not merged.

| docs | dim | space | data | segments | recall@10 | recall@100 | mean search (k=10) |
|---|---|---|---|---|---|---|---|
| 20,000 | 128 | l2 | clustered | 3 | 1.000 | 1.000 | 0.15 ms |
| 100,000 | 128 | l2 | clustered | 14 | 0.994 | 0.999 | 0.6 ms |
| 100,000 | 128 | cosinesimil | clustered | 14 | 0.992 | 1.000 | 0.6 ms |
| 100,000 | 128 | innerproduct | clustered | 14 | 1.000 | 1.000 | 0.6 ms |
| 100,000 | 768 | cosinesimil | clustered | 70 | 0.980 to 0.992 | 0.9995 | 4 ms |
| 500,000 | 128 | l2 | clustered | 70 | 0.945 to 0.964 | 0.997 | 2.4 ms |
| 500,000 | 128 | cosinesimil | clustered | 70 | 0.968 | 0.997 | 2.6 ms |
| 500,000 | 128 | innerproduct | clustered | 70 | 0.998 | 1.000 | 2.1 ms |
| 100,000 | 128 | l2 | uniform | 15 | **0.62** | 0.83 | 0.9 ms |

Reading: on clustered data recall@10 is 0.94 to 1.0 and falls as segments multiply (each segment's graph is searched with beam `k`); on uniform 128-d data it is 0.62. That is the shape of Lucene's HNSW with no extra beam, which is what the stock plugin's `lucene` engine runs, so it is parity, not a regression; it was not compared against a stock node. Queries per row: 100 (50 or 20 for the largest, so 500,000 rows carry about ±0.02 of noise).

## Graph-build memory

Counting allocator over the whole ingest of one shard (documents parsed, buffered, flushed into segments held in an in-memory directory). The writer flushes by its indexing buffer, which counts vectors, so a segment's size is set by the buffer, not by the index.

| docs | dim | raw vectors | ingest peak above start | segments held after | transient above held |
|---|---|---|---|---|---|
| 100,000 | 128 | 49 MiB | 195 MiB | 154 MiB | 40 MiB |
| 100,000 | 768 | 293 MiB | 944 MiB | 905 MiB | 39 MiB |
| 500,000 | 128 | 244 MiB | 871 MiB | 773 MiB | 97 MiB |

The held figure measures the in-memory directory after commit. An active writer shard uses the same directory type and retains its committed files locally after publishing them to object storage. The transient figure, peak minus held, estimates 39 to 97 MiB of additional flush and build heap for segments of about 1,400 (768 dimensions) to 7,000 (128 dimensions) vectors. These runs measured allocator usage. The later native-format measurements report merge reservations separately.

## Requests

`knn_requests` on an index of 100,000 documents of 128 dimensions (47 MB), cold page cache for each row, against the in-process emulator and against RustFS 1.0.1 (the server crate from crates.io, built here with Rust 1.98.1; the `RUSTFS_BIN` run of the test starts it on loopback). The two stores gave the same counts:

| segments | step | term search | knn search |
|---|---|---|---|
| 10 | open the shard | Get=2, GetRange=61 | Get=2, GetRange=61 |
| 10 | first search | 0 | 0 |
| 10 | second search | 0 | 0 |
| 1 | open the shard | Get=2, GetRange=13 | Get=2, GetRange=13 |
| 1 | first search | 0 | 0 |

A `knn` search makes no request a term search does not, and no LIST. The open reads the whole index (47 MB read at open in both rows, whatever the segment count), so the searches have nothing left to fetch: the cause is the engine's warm of every vector file at open, not the open prefetch (docs/specs/reader-vector-warm moves it to the first `knn` search: the term row then reads 2.67 MB in 43 requests, the `knn` row the same 47 MB in 53 requests, on the emulator and RustFS 1.0.6). What an index of many gigabytes of vectors costs to open is not measured here, and a host whose page cache spills to disk was not tried.

## Verdict

- Requests: no change from a non-vector index, on the emulator and on RustFS 1.0.1. Indexes much larger than 47 MB, and a disk-spilling cache, not measured.
- Memory: the flush working set above the held segments was 39 to 97 MiB a segment in the three runs; it was not measured against the node's pool.
- Recall: matches the stock algorithm; falls under 0.65 on uniform random vectors and near 0.95 at 500,000 unmerged clustered vectors.

## Known limits

- **Recall on uniform high-dimensional data is about 0.62 at recall@10 (0.83 at 100).** It is a limit of the algorithm, not of this port: HNSW with beam `k` and no extra fan-out finds fewer true neighbours when points have no cluster structure, and the stock plugin's `lucene` engine does the same. `method_parameters` (a wider beam) is refused as unsupported by the `knn` query, so a caller cannot ask for more depth yet.
- Recall falls as unmerged segments multiply (each graph is searched with beam `k`): 0.94 to 0.96 at 500,000 vectors in 70 segments, against 0.99 or more at 100,000 in 14.
- Not measured: a stock node's recall on the same data, RustFS 1.0.6 (only 1.0.1 builds from crates.io), indexes much larger than 47 MB, and segments after a merge.

## Native ANN reindex and search

The HTTP S3 emulator run used 1,536 float vectors of 32 dimensions, L2 scoring, and top-10 search with hit sources. Each Lucene HNSW source was loaded in three batches and refreshed before synchronous reindex. The target was explicitly refreshed. The test confirmed the IVF and Disk HNSW codec files in the published manifests before restarting the reader. Demand paging and paired Disk HNSW staging were available on the Linux host. The run used one Rayon worker and completed in 507.75 seconds.

| Target format | Reindex requests | Reindex read bytes | Reindex write bytes | Refresh requests / read bytes / write bytes | Cold search requests / read bytes | Warm search requests / read bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lucene HNSW | 1,688 | 259,571 | 889,114 | 8 / 779 / 251,403 | 4 / 258,633 | 0 / 0 |
| Native IVF | 1,674 | 260,203 | 893,881 | 2 / 0 / 485,911 | 4 / 499,227 | 0 / 0 |
| Disk HNSW | 1,683 | 260,365 | 898,851 | 4 / 167 / 718,784 | 7 / 726,316 | 0 / 0 |

Each cold search issued two GETs. Lucene HNSW and IVF added two Range GETs, and Disk HNSW added five. Searches issued zero PUTs and LISTs. The HNSW refresh window included four GETs and four PUTs. IVF recorded two PUTs, and Disk HNSW recorded two GETs and two PUTs. Reindex and refresh totals include background maintenance that ran in those windows. Disk HNSW read 2.81 times the cold bytes of Lucene HNSW on this fixture.

Reindex submitted a separate write for each document in all three runs. Reindex recorded 1,556 PUTs for Lucene HNSW, 1,555 for IVF, and 1,557 for Disk HNSW. The current route sends each hit to the bulk writer as a single-item request.

A separate cold lexical query on the Disk HNSW target read neither graph payload. The first top-10 vector query read the codes and nodes once each. A top-100 query then read neither payload. These emulator measurements cover one data shape, with range staging under a smaller cache covered by the Lucene-Rust integration fixture.

A run before paired quota admission completed in 477.92 seconds. Cold searches also used four, four and seven requests, reading 258,688, 499,227 and 726,339 bytes respectively. Warm repeats transferred zero bytes in zero requests.

### Earlier raw-vector fallback runs

The HTTP S3 emulator counted real requests from a booted node on WSL. The fixture used 512 float vectors of 32 dimensions with L2 scoring and demand paging available. It ran `POST /_reindex` from the same Lucene HNSW source shape into each target, then published the target with `POST /_refresh`. It restarted the node and ran the same top-10 query twice, fetching hit sources. The test cluster used direct commit publication and disabled the tail overlay. These three runs preceded the local Disk HNSW staging path. Boot, index creation and source seeding occur outside the measured phases. Counts are emulator totals within each operation window and may include maintenance. Byte totals are metered payload bytes.

| Target format | Reindex requests | Reindex read bytes | Reindex write bytes | Refresh requests / write bytes | Cold search requests / read bytes | Warm search requests / read bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lucene HNSW | 600 | 83,257 | 1,258,044 | 2 / 24,718 | 9 / 148,226 | 0 / 0 |
| Native IVF | 600 | 83,499 | 1,696,926 | 2 / 31,896 | 9 / 264,981 | 0 / 0 |
| Disk HNSW | 600 | 83,785 | 1,251,761 | 2 / 25,342 | 9 / 147,820 | 0 / 0 |

In the first run, each reindex issued 38 GETs, one ranged GET, 560 PUTs and one DELETE. Refresh added two PUTs and read no bytes. Cold search issued two GETs and seven ranged GETs. Both searches issued zero LISTs and PUTs.

The second run produced the following counts. Warm repeats again issued zero requests and transferred zero bytes for every format.

| Target format | Reindex requests / read bytes / write bytes | Refresh requests / read bytes / write bytes | Cold search requests / read bytes |
| --- | ---: | ---: | ---: |
| Lucene HNSW | 601 / 83,257 / 1,280,998 | 4 / 37 / 26,012 | 10 / 158,619 |
| Native IVF | 601 / 83,499 / 1,726,529 | 4 / 61 / 32,149 | 10 / 280,387 |
| Disk HNSW | 600 / 83,785 / 1,255,334 | 2 / 0 / 24,896 | 9 / 147,797 |

Compared with the first run, Lucene HNSW and IVF each recorded one more reindex PUT, one more refresh GET and PUT, and one more cold ranged GET. Disk HNSW recorded the same request counts. Native IVF read 77–79% more cold bytes than Lucene HNSW across the two runs. Disk HNSW read about 148 KB cold in both runs. This cache-fitting fixture and single query leave recall, reserved memory, request depth and cost on indices larger than cache unqualified.

A third run with the native query validation in place completed all three formats in 172.28 seconds. Here reindex includes publishing the target with `_refresh`.

| Target format | Reindex and refresh requests | Reindex and refresh read bytes | Reindex and refresh write bytes | Cold requests / read bytes | Warm requests / read bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Lucene HNSW | 602 | 83,263 | 1,285,505 | 9 / 148,225 | 0 / 0 |
| Native IVF | 602 | 83,505 | 1,727,177 | 9 / 264,983 | 0 / 0 |
| Disk HNSW | 602 | 83,791 | 1,280,071 | 9 / 147,819 | 0 / 0 |

Each row recorded 38 GETs, one Range GET, 562 PUTs and one DELETE during reindex and refresh. Each cold search recorded two GETs and seven Range GETs.

At 512 vectors the target was below Lucene's graph threshold, so the Disk HNSW rows measured exhaustive fallback over raw vectors. The expanded fixture checks the published codec files before measuring search and uses 1,536 vectors so that the Disk HNSW layout can be built.

```text
cargo test --locked -p oss-node --features reader,writer,coordinator --test server native_ann_s3_cost -- --ignored --nocapture
```

Run each method's writer heap measurement in a fresh process. The harness
checks that it wrote IVF or Disk HNSW files before reporting native results.
The merge report compares the writer's requested reservation with the
counting allocator's upper bound on additional heap. A process peak from
an earlier phase can raise that bound.

The WSL debug runs below used four ingestion batches on an in-memory writer directory, two Rayon threads, and clustered float L2 data. The refresh column includes any merge triggered by that refresh. These runs used the original merge reservation of twice the input bytes.

| Format | Vectors × dimensions | Refresh heap upper bound | Largest merge reservation | Merge heap upper bound |
| --- | ---: | ---: | ---: | ---: |
| Lucene HNSW | 8,192 × 128 | 12,605,674 B | 19,887,390 B | 15,125,601 B |
| Native IVF | 8,192 × 128 | 19,803,226 B | 26,704,618 B | 21,185,835 B |
| Disk HNSW | 8,192 × 128 | 22,381,628 B | 28,757,936 B | 23,418,767 B |
| Native IVF | 4,096 × 8 | 539,635 B | 1,220,072 B | 1,431,014 B |
| Disk HNSW | 4,096 × 8 | 2,149,453 B | 2,089,946 B | 2,917,503 B |
| Native IVF | 4,096 × 768 | 35,471,040 B | 104,395,146 B | 34,909,140 B |
| Disk HNSW | 4,096 × 768 | 46,826,203 B | 112,308,812 B | 45,272,409 B |

In both eight-dimensional runs, the measured heap upper bound exceeded the old reservation. The revised guard uses the physical bytes and maximum document count of each selected native merge group. A per-document allowance accounts for constructing native vector files even when the inputs contain no graph. `KNN_CHECK_MERGE_RESERVATION=true` checks each merge window against its own reservation. Flush-only reservation and larger production-shaped runs remain separate checks.

```sh
for method in hnsw ivf disk_hnsw; do
  KNN_METHOD="$method" KNN_N=8192 KNN_DIM=128 KNN_BATCH=2048 KNN_MERGE=true \
    cargo test --locked -p oss-writer --release --test knn_measure -- measure --exact --ignored --nocapture
done
```

To check the eight-dimensional case, set `KNN_N=4096 KNN_DIM=8 KNN_BATCH=1024 KNN_CHECK_MERGE_RESERVATION=true` and run the two native methods.

### File-backed writer experiment

Four fresh processes on Linux indexed 16,384 clustered, 32-dimensional float L2 vectors in batches of 1,024, using one Rayon worker. Each run committed 16 segments. The harness measured the increase in allocator bytes from ingest start, with the shard dropped before reading the retained bytes. The file-backed runs used a temporary memory-mapped directory.

| Format | Directory | Ingest heap peak increase | Retained heap increase |
| --- | --- | ---: | ---: |
| Native IVF | In-memory | 12,714,386 B | 9,799,541 B |
| Native IVF | File-backed | 2,944,003 B | 20,985 B |
| Disk HNSW | In-memory | 15,190,134 B | 12,266,007 B |
| Disk HNSW | File-backed | 3,252,200 B | 20,979 B |

The experiment accounts for allocator heap. File space and kernel page cache are separate. The active writer still uses the in-memory directory, and converting it requires bounded local storage and publisher and takeover tests.

## IVF spill (SOAR), step 0: nprobe at equal recall (provisional)

Spec: [ivf-spill](specs/ivf-spill/SPEC.md). In-process `ivf_bench` (lucene-rust 99ec1559, release, 4 cores, emulator-free: no page cache, no object store), 100,000 synthetic vectors of 32, 128 and 768 dimensions, clustered and low-rank (generator `ivf-gen.py`, seeds 1 to 3 at 128 dimensions), L2, cluster size 128 (the node's), BBQ codes, f32 rerank vectors, rerank 200, 500 queries, `--no-calibrate`, spill off and lambda 0.5, 1.0, 2.0. Smallest `nprobe` reaching recall@10 of .90 and .95:

| Set | Entries | nprobe .90 / .95, no spill | nprobe .90 / .95, spill (any lambda) | Latency at .95 (in process) |
| --- | ---: | ---: | ---: | ---: |
| clustered 32 | 2x | 4 / 6 | 3 / 3 | 42 us to 65-98 us |
| clustered 128 (3 seeds) | 2x | 4-6 / 6 | 3 / 4 | 44-62 us to 81-115 us |
| clustered 768 | 2x | 6 / 6 | 3 / 3-4 | 202 us to 180-206 us |
| low-rank 32 | 2x | 12 / 16 | 6 / 8 | 49 us to 89 us |
| low-rank 128 (3 seeds) | 2x | 12 / 16 | 6 / 8-12 | 58-72 us to 101-162 us |
| low-rank 768 | 2x | 12 / 16 | 6 / 8 | 165 us to 237-282 us |

Reading, not a decision: spill halves the clusters probed (and so the posting-list ranges a cold search fetches) at equal recall, but doubles the entries, so the codes scanned per query are equal on low-rank data and about 1.5x on clustered data, and in-process latency is 1.1x to 2.4x worse (higher at 32 and 128 dimensions, equal at 768 on clustered). The lambdas are within noise of each other. Segment bytes grow by the codes only (the f32 vectors are stored once): about 3 MB on 55 MB at 128 dimensions (about 6%) and 1.8 MB on 14 MB at 32 (about 14%), estimated from the code size, not measured. Whether the halved probe count pays for itself in requests, bytes per query and cache hit rate is step 1 of the spec and is NOT RUN: it needs a counting directory over the page cache, which `ivf_bench` does not have. No default or format change follows from this table.
