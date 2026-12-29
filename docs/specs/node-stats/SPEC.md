# `_nodes/stats` and `_cluster/stats`

## Serves

Stock compatibility for the calls monitoring clients make on start and on every scrape: the Prometheus opensearch-exporter, Metricbeat's node_stats and cluster_stats, and Datadog read `GET /_nodes/_local/stats` (`/_nodes/stats` when told to cover every node) and `GET /_cluster/stats`. `_nodes/stats` was refused with 501 and `_cluster/stats` had no route, so those clients failed at start. The answers look like stock's in shape, and the fields this node cannot measure are present as zeros of the right type, so a client that decodes into fixed types or checks required fields does not fail.

Two design reviews and a tie-break (2026-12-03) chose the shape. A node answers for itself alone and never fans out: every scraper polling every node's stats would make requests grow with the square of the nodes, and listing peers with empty sections would give a client fake all-zero series that flip as a load balancer picks another node. A node's measures are scraped where it runs, through `_nodes/_local/stats` or `GET /_prometheus/metrics`.

## Change

- `GET /_nodes/stats`, `/_nodes/stats/{metric}`, `/_nodes/{node_id}/stats` and `/_nodes/{node_id}/stats/{metric}` answer `NodesStatsResponse`'s body with one node: the answering one. `_all`, `*`, `_local`, `_master`, `_cluster_manager`, no node id, and the node's own id or name select it. `_nodes.total` and `successful` are 1. A name matching no live node selects none (`total` 0, `nodes` `{}`), as stock answers it.
- A node id naming another live node answers 501 `unsupported_nodes_api`, naming that node's own `_nodes/_local/stats`. Forwarding to named peers may follow.
- Each node: `timestamp`, `name`, `transport_address`, `host`, `ip`, `roles`, `attributes` as `_nodes` draws them, and the sections `indices`, `os`, `process`, `jvm`, `thread_pool`, `fs`, `transport`, `http` and `breakers`. A metric segment keeps only the sections named; an unknown metric is 400 "unrecognized metric", as in `_nodes`.
  - Measured on Linux from `/proc`: `process.open_file_descriptors`, `max_file_descriptors`, `cpu.total_in_millis`, `cpu.percent` (since the previous call, against every CPU of the host, as the JVM's process load is), `mem.total_virtual_in_bytes`; `os.cpu.percent` (since the previous call), `os.cpu.load_average`, `os.mem` and `os.swap`. `jvm.mem.heap_used_in_bytes` and `heap_committed_in_bytes` are the process's resident memory, and `heap_max_in_bytes` the host's memory, so a heap gauge reads the process's footprint. `jvm.uptime_in_millis` is the time since the node started.
  - Zeros of stock's shape: `indices` (docs, store, indexing, get, search, merges, refresh, flush, query_cache, fielddata, request_cache, segments, translog), `jvm.gc.collectors.{young,old}`, `jvm.mem.pools.{young,survivor,old}`, `thread_pool.{get,write}` (and `thread_pool.search` on a node with no search gate). `breakers` is `{}`.
  - Measured on the node, no request to the store or a peer: `fs` is `statvfs` of the local store directory (a file store) and the page cache's disk directory, one `data` entry per distinct mount with its mount point and type from `/proc/self/mountinfo`, `total` their sum, and `io_stats` the block device's counters from `/proc/diskstats` (operations, kilobytes, times, queue) where the kernel names one: a container on an overlay or a host with no matching device has no `devices` and zero totals. `transport` is the node's own transport: `server_open` the inbound channels, `total_outbound_connections` the outbound sockets, and `rx_count`, `tx_count`, `rx_size_in_bytes` and `tx_size_in_bytes` the frames and wire bytes (handshakes included, pings not) the server and client moved, each counted once by atomics where the frame is written or read whole.
  - Elsewhere than Linux the measured fields are zeros too.
- `GET /_cluster/stats` and `/_cluster/stats/nodes/{node_id}` answer `ClusterStatsResponse`'s body from the live leases: `_nodes` counts, `cluster_name`, `cluster_uuid` `_na_`, `timestamp`, `status` `green`, `indices.shards.total` the sum of the shards the leases hold, `nodes.count` by role, `nodes.versions`, and the answering node's `os` and `process` figures. `indices.count`, `docs` and `store` are 0: nothing counts them cluster-wide at a constant cost. An unreadable membership answers 503, as the other membership routes do.
- `/_nodes/usage`, `/_nodes/hot_threads` and `/_nodes/reload_secure_settings` stay 501.
- With security on, each node-stats path requires `cluster:monitor/nodes/stats` and the cluster-stats paths require `cluster:monitor/stats`.

No switch: the old behaviour was a refusal, and the new one adds no store request.

## Acceptance criteria

- AC-1: `GET /_nodes/stats`, `/_nodes/_local/stats`, `/_nodes/_all/stats`, `/_nodes/_master/stats` and `/_nodes/<own id>/stats` answer 200 with `_nodes.total` 1 and the answering node alone, keyed by its id, with `name`, `host`, `roles` and every section above, and send no request to the store.
- AC-2: the fields Metricbeat requires are present with numeric values: `jvm.mem.heap_used_in_bytes`, `heap_max_in_bytes`, `jvm.mem.pools.{young,survivor,old}.used_in_bytes`, `jvm.gc.collectors.{young,old}.collection_count`, `indices.docs.count`, `indices.store.size_in_bytes`, `indices.segments.count` and `memory_in_bytes`; on Linux `process.open_file_descriptors` and `os.mem.total_in_bytes` are above 0.
- AC-3: `/_nodes/stats/jvm,os` keeps only those two sections; `/_nodes/_local/stats/nope` answers 400 "unrecognized metric"; a name matching no node answers `total` 0.
- AC-4: `/_nodes/<another live node>/stats` answers 501 naming that node's `_nodes/_local/stats`; `/_nodes/usage` and `/_nodes/hot_threads` still answer 501.
- AC-5: `GET /_cluster/stats` answers 200 with `nodes.count.total` the live nodes, a count for each role, `nodes.versions`, `indices.shards.total` the sum of the leases' held shards, `indices.count` 0, and no store request; an unreadable membership answers 503.
- AC-7: `thread_pool.search` is the search gate's own counters when one is installed (a gate with no slots is not installed, so the pool reads zeros): `threads` and `largest` its slots (permits, not OS threads), `active` the permits held, `queue` the searches waiting, `completed` the searches admitted a permit, `rejected` the searches that ran without a permit because the gate was full or its waiters at the cap (stock would have queued or rejected them: the overload signal). Searches running without a permit are not in `active`, so it can read full while more run. `get` and `write` stay zeros. `jvm.threads.count` and `peak_count` are the process's thread count from `/proc/self/status` (the peak is not tracked, so it equals the count). No store request: both read counters the node already keeps.
- AC-8: `http.current_open` is the connections the HTTP server holds open and `http.total_opened` the connections it has accepted since start (the server's own counters; no store request).
- AC-9: `fs.total` is the sum over the node's distinct mounts of `statvfs` capacity, with `available_in_bytes` at most `free_in_bytes` at most `total_in_bytes`, `fs.data` has one entry per mount, and `io_stats` carries stock's `total` operation, kilobyte, time and queue fields (zero where no block device is named). No store request.
- AC-10: `transport` draws the transport's counters, and both ends of a call count the same wire bytes: a client's `tx_size_in_bytes` equals the server's `rx_size_in_bytes` for the frames between them.
- AC-6: every node-stats path requires `cluster:monitor/nodes/stats`. `/_cluster/stats` and its node selector variant require `cluster:monitor/stats`.

## Test plan

`crates/node/tests/it/nodes_routes.rs` (AC-1 to AC-5, AC-9, AC-10 for the section's shape), `crates/transport/tests/it/wire/loopback.rs` (AC-10), `crates/node/src/node_io/fs.rs` (AC-9) over a real server socket and the emulator; the `/proc` readers' unit tests in `crates/node/src/proc_stats.rs`; AC-6 in `crates/node/src/security_authz/tests.rs`.

## S3 request budget

None. The routes read the membership the node already refreshes and a few `/proc` files, `statvfs` and a handful of relaxed atomic additions per transport frame.

## CPU and memory

Six `/proc` reads and a listing of `/proc/self/fd`, a few kilobytes of JSON. `_cluster/stats` makes one pass over the live leases.

## Risks

- A dashboard pointed at `/_nodes/stats` through a load balancer shows one node a scrape. It is documented: scrape each node's `_nodes/_local/stats`.
- `jvm` figures are the process's, not a heap's: a heap-percent alert reads the process's share of the host.
