# Stock shards on a Rust node: search

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S6 of the M4 plan, M4 acceptance item 5: search and get on a stock shard held by Rust answer equal to the same shard on Java. Until now a Rust member refused every search of a stock copy it held by name; gets and mgets were already served (S5a).

## Change

- `crates/node/src/stock/stock_shards/search.rs`: a search of a stock copy held here, primary or replica.
  - **The reader.** A refresh of a stock copy here is a Lucene commit, and the engine opens its reader on each one. A search takes that reader with its segments shared, so nothing is read again. The copy keeps it until the next refresh, with the index's metadata, so the reader and its query cache are shared by every search in between (`IndexShard.acquireSearcher`).
  - **The metadata.** It comes from the applied state's index metadata: the mapping, the analyzers and normalizers of `index.analysis` (the mapping reads with their names, as a serverless index's does), the settings, and `index.knn: false` for exact vector search. It is read again when the index's mapping or settings version moves.
  - **The shard kind.** `Stock` is an `oss_search::kind::ShardKind` whose files the reader already holds, so a search reads nothing through a directory. Disk HNSW graphs are not staged.
  - **The search.** The query, the hit rows and the sort shapes run through `oss-search` as on a bucket shard (`search_at_effort`, `fetch_rows`, `search_sort_shape::shapes`), the hits' bytes asked of the query pool first.
  - **Refresh on search.** A search of a copy whose last refresh for a search is older than `index.refresh_interval` refreshes it first, as a search-idle Java shard does. The interval is read in every unit of Java's `TimeValue`, one second when unset or unreadable. At `-1` a search refreshes nothing.
  - **Refresh after a reopen.** A copy opened from its own files, a replica whose recovery finished, and a copy reset to its global checkpoint are refreshed once open, so what the translog replayed is searched, as Java refreshes after a translog recovery and after a peer recovery.
  - **A failed engine.** A refresh that fails, or a copy whose engine failed before, shuts the copy as any request it fails does; later searches answer shard-not-found.
  - **Not held.** A copy not held here, one still recovering, or an index the applied state no longer holds (or holds under another uuid) answers shard-not-found, so the coordinator tries another copy.
  - **Vector mode.** A stock index builds vector graphs only at `index.knn: true`, so unset it is searched exactly, as the k-NN plugin does.
- `crates/node/src/stock/data_plane/search_answer.rs`: the half of a hybrid copy's search that turns a shard's hits into its stock answer (the source converted, the rows and sort values held in the query pool until the context is freed, the failure mapping). It moved out of `data_plane/search.rs` unchanged, and the stock copies use it too.
- `crates/node/src/stock/config.rs`: a member holding stock shards searches in a query pool of the member's query share (15%) of `serverless.node.memory_bytes`, the existing node-local value, read and bounded as a serverless node reads it. A member that also serves a storage mode shares its writers' query pool instead, so the node has one.
- `crates/search/src/shared_mapping.rs`: `SharedMapping::parse` is public, so a caller can choose the analyzer pins and the vector mode.

Not in this slice:
- **A scheduled refresh.** A copy is refreshed by a search past its interval, by an explicit refresh, or by a bulk that asks for one. Nothing refreshes a copy nobody searches, which is Java's search-idle behaviour applied to every copy. Java also refreshes on a timer a shard whose interval is set explicitly. The visibility a search sees is the same, and the difference is the cost of that timer, which belongs with S7's indexing profile.
- **Custom analyzers when writing.** The stock engine builds a document with the mapping alone, so a text field that names an analyzer of `index.analysis` is not indexed with it. A search analyses the query with it, so such an index answers differently from Java until the writer takes the analysis settings. This is the next fix.
- **A refresh off the write lock, and its cost.** A search takes its reader under the copy's lock, so it waits for a bulk under way on that copy. A refresh here is a Lucene commit with its fsync, and the engine then opens a whole new reader, reading every file of the copy again (`Shard` opens its reader with `DirectoryReader::open`, not a reopen). A searched copy taking writes pays that up to once an interval, under the lock. Both belong to S7's profile.
- **The cluster's default refresh interval** (`cluster.default.index.refresh_interval`) is not read; an index without its own interval refreshes on search at one second.
- **`_routing` in hits.** A hit carries no `_routing` value, as on a hybrid copy; Java writes it for a document indexed with routing.
- **Memory of the kept view.** The view holds the reader it copied until the next search of the copy after a refresh, so segments a later commit dropped stay in memory until then. The engine's reader holds every file's bytes (`FsDirectory` reads files whole), and neither is counted in a pool yet.
- **Disk HNSW** graphs, which need staging on local disk.

## Acceptance criteria

- AC-1: A copy held here answers a query over its last refresh: totals, hits, rows with their sources, a window smaller than the total, and a delete gone once refreshed.
- AC-2: A search refreshes a copy whose interval has passed, and not one within its interval or at `-1`; the interval reads in every unit of Java's `TimeValue`.
- AC-3: A copy's view is kept until a refresh or a change of the index's mapping or settings version.
- AC-4: A copy not held here, closed, of an index not in the applied state or of another uuid answers shard-not-found; a refresh that fails shuts the copy.
- AC-5: The metadata carries the index's analyzers, its settings and its vector mode (exact unless `index.knn: true`), and its mapping reads with the analyzers it names.
- AC-7: A search sorted by a field answers in its order with its sort values and no scores.
- AC-8: A member holding stock shards searches in its query share of its memory, refused below the smallest memory the pools need.
- AC-6: On the stock rig, one shard with a copy on `stock-1` and a copy on the Rust member, in both directions, answers 17 searches (term, terms, range on longs and dates, ids, exists, bool, match scored and with `and`, from and size, source filtering, field sorts, and terms, metric, histogram, date histogram and nested aggregations), 14 gets (realtime and not) and an mget alike when pinned to each copy (`rig_compare.py`).
