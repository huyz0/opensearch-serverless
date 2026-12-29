# Index `_stats`

## Serves

Stock compatibility for `GET /_stats`, `/_stats/{metric}`, `/{index}/_stats` and `/{index}/_stats/{metric}` (`RestIndicesStatsAction` at 3.10.0), which exporters, dashboards and clients read for an index's document count and size. Each answered 400 "no handler found".

## Change

- The names are the ones `_cat/indices` takes: a name, a list, a prefix pattern or an alias. `_all`, or no name, means every index. A name that does not exist gets 404 `index_not_found_exception`.
- The answer has stock's shape:
  - `_shards` (`total`, `successful`, `failed`);
  - `_all` with `primaries` and `total`;
  - `indices`, holding each index's `uuid`, `primaries` and `total`.
  
  `primaries` equals `total`, because there are no replicas. `level=cluster` leaves `indices` out. `level=shards` is answered as `indices`, and any other `level` gets 400 as in stock.
- The metrics are stock's: `docs`, `store`, `indexing`, `get`, `search`, `merge` (drawn as `merges`), `refresh`, `flush`, `warmer`, `query_cache`, `fielddata`, `completion`, `segments`, `translog`, `request_cache` and `recovery`. A metric path keeps only the metrics it names. An unknown metric gets 400 `illegal_argument_exception`, and so does `_all` named beside another metric.
- `docs` and `store` are read from each live shard's commit manifest, but only when the metric path names them. `docs.count` is the live count the manifest records ([ADR 0111](../../adr/0111-a-commit-manifest-carries-its-live-document-count.md)) and `docs.deleted` is 0. `store.size_in_bytes` is the sum of the commit's file lengths, as `_cat/indices`' `store.size` sums them ([cat-store-size](../cat-store-size/SPEC.md)), and `reserved_in_bytes` is 0. A shard that has published nothing counts 0. If any shard fails to read, or has a manifest with no live count, that index's metric is left out, and so is the same metric in `_all`. It is never a short sum.
- **Differs:**
  - With no metric path, stock draws every metric. Here every metric is drawn except `docs` and `store`, which are left out, so the plain call reads no shard. Three design reviews chose this: a plain call is what exporters poll every 10 to 60 seconds, and at the cap that would be about 864,000 GETs a day for each poller. A caller who wants the counts names them, as in `/_stats/docs,store`.
  - The other metrics are stock-typed zeros, the same ones `_nodes/stats` draws. Per-node counters would change depending on which node behind the load balancer answered.
- At most 100 shards are read in one request, as for `store.size`. Past that, a request naming `docs` or `store` is refused 400 `too_many_shards` before any commit is read. `_shards.total` counts the live shards of the named indices, and `_shards.failed` counts the reads that failed.
- With security on, `/{index}/_stats` is the index's `indices:monitor/stats` action. `/_stats` has no row of its own and needs `all_access`, as `_cat/indices` does.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: over an index of two shards, one with a commit of files totalling 1,320 bytes and 7 live documents and one that has published nothing, `GET /logs/_stats/docs,store` answers:
  - `indices.logs.primaries.docs.count` 7 and `store.size_in_bytes` 1,320, the same under `total` and under `_all`;
  - `_shards` with `total` 2, `successful` 2 and `failed` 0;
  - the index's `uuid`;
  - no other metric.
- AC-2: that request costs one GET for the descriptor and one GET per shard, with no LIST (`index.stats.requests`).
- AC-3: `GET /logs/_stats` draws every metric except `docs` and `store` (including `indexing.index_total` 0 and `merges`), and its only GET is the descriptor's. `GET /_stats/bogus` and `GET /_stats/_all,docs` get 400. `level=cluster` leaves `indices` out, and `level=bogus` gets 400.
- AC-4: a shard whose manifest records no live count leaves its index's `docs` out, and `_all`'s too, while `store` is still drawn.
- AC-5: 100 shards are read, one GET each. Past 100 shards, `/_stats/store` gets 400 `too_many_shards` with no commit read, and `/_stats` still answers.
- AC-6: `GET /missing/_stats` gets 404, and `GET /_stats/docs` over two indices counts both indices. A plain `GET /_stats` over them costs one LIST page and one GET for each descriptor (`index.stats.all.requests`).
- AC-7: a shard whose manifest does not parse is counted in `_shards.failed`. Its index's `docs` and `store` are left out, and so are `_all`'s, while another index's are still drawn.

## Test plan

`crates/node/tests/it/index_stats.rs`, over the cluster route rig and the emulator, publishing manifests to the commit registers.

## S3 request budget

One GET for each named index's descriptor, as `_cat/indices` makes. A prefix pattern or no name also costs one LIST page for each 1,000 names, and matches at most 1,000 indices. So a plain `/_stats` over a tenant's indices still costs a GET for each index on every poll, the same cost as `_cat/indices`: 1,000 indices polled every 10 s is about 8.6 million GETs a day for each poller. Naming the indices, or polling less often, is the lever. When `docs` or `store` is named, one more GET for each live shard's commit register, four at a time, at most 100. Nothing on a timer.

## CPU and memory

One manifest at a time for each reader (1 MiB buffers, four readers, as for `store.size`). One entry for each live shard, at most 100 when shards are read. Without `docs` or `store`, one entry for each index, bounded by the pattern cap.
