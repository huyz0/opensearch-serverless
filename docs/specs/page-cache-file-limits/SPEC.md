# Page cache: bound the files read whole, and read through without `userfaultfd`

## Serves

ADR 0004 (bounded memory) and the disk-based text search lucene-rust exposes (`PageCacheConfig::heap_budget`, `spill_min_bytes`, `spill_budget`, `demand_paging`). The node built its page cache with the engine's defaults: files the engine reads whole (terms index, norms, stored-fields index, live docs; every file on a host without `userfaultfd`) were held on the heap with no bound, and the disk tier's spill of large files on such a host had none either.

## Change

Four node-scope cluster settings, OpenSearch style (set with `PUT /_cluster/settings`, persisted in the cluster register, read once at node start like `serverless.lease.ttl_millis`), passed to the page cache. They are registered and listed in `persisted::moved()`; the `OSS_PAGE_CACHE_HEAP_BYTES`, `_SPILL_BYTES` and `_DEMAND_PAGING` names are only the internal lookup the register answers through, and a variable set in the environment is ignored with a warning naming the setting.

- `serverless.page_cache.heap_bytes` (0 to 1 PiB, default 0): the most bytes of files held whole on the heap at once. 0 leaves the engine's default (unbounded). A value from 1 up to 16 MiB is raised to 16 MiB. A file that would pass the bound fails to open (an I/O error, so the search answers 5xx or a shard failure, never an out-of-memory kill).
- `serverless.page_cache.spill_bytes` (0 to 1 PiB, default 0): on a node with the disk tier (`OSS_PAGE_CACHE_DIR`, bootstrap), the most bytes of files streamed to local disk, where demand paging is unavailable, that may be open at once. 0 leaves the engine's default (unbounded). A node without the tier ignores it, because the register is shared.
- `serverless.page_cache.max_inflight_bytes` (0 to 1 PiB, default 0): the most bytes of ranged object-store requests the cache holds in flight at once, the heap its fetching may use. 0 leaves the engine's 512 MiB. A value under one request (8 MiB) is raised to it, one over the `page_cache` memory pool is held to the pool, and a pool under one request leaves the default (the register is shared and cannot refuse a start). It changes latency and heap, not the number of requests.
- `serverless.page_cache.demand_paging` (default true): false makes the engine read through, which is how a host that cannot or must not use `userfaultfd` runs and how this path is tested on a host that can.

`GET /_nodes/stats` carries a `page_cache` section: `demand_paging_available`, `heap_open_bytes`, `heap_opens`, `demand_paged_opens`, `spill_open_bytes`, `spill_opens`, `disk_footprint_bytes`, `store_requests` and `store_fetched_bytes`, from one read of the cache's counters (no store request). A register heap bound under the 16 MiB floor is named in a start-up warning.

## Acceptance criteria

- AC-1: with nothing set the limits are 0, 0 and true; non-numbers and out-of-range values are refused; a heap bound under 16 MiB is raised to it; a spill bound with no tier reads as 0.
- AC-2: the page cache the node builds carries the configured `heap_budget`, `spill_budget` and `demand_paging`; with nothing set it is the engine's default.
- AC-3: with demand paging off, the tier set and the bounds set, a search over a segment answers as with demand paging.
- AC-4 (stats): the page cache's counters are reported in `_nodes/stats` under `page_cache`.
- AC-5: the three keys are registered node settings, the register's value decides them whatever the environment says, a variable set in the environment is ignored and named, and a heap bound under the floor is named in a warning.
- AC-6: a heap bound makes a whole-file open past it fail before any byte is fetched, and the bound is returned when the file's input drops.

- AC-7: `max_inflight_bytes` reaches the page cache as set, 0 leaves the engine's default, a value under one request is raised to it and one over the `page_cache` pool is held to it.

## Test plan

AC-1: `crates/node/src/boot/config/tests/resident.rs`. AC-2: unit test in `crates/node/src/page_cache_disk.rs`. AC-3: `crates/node/tests/it/page_cache_limits.rs`. AC-4: the unit test in `crates/node/src/nodes_stats.rs`. AC-5: `crates/node/src/boot/persisted_tests.rs` and `the_nodes_settings_form_a_valid_registry`.

## S3 request budget

None added: no variable changes which ranges are fetched. LIST 0, HEAD 0, PUT 0. A refused open fetches nothing.

## Memory

Bounds memory that was unbounded: the heap held by whole-file reads is at most `OSS_PAGE_CACHE_HEAP_BYTES` once set (an open also holds up to about twice the file while it reads, per the engine's note).

## Switch

The three settings are the switch; the defaults keep today's behaviour, and the `OSS_PAGE_CACHE_*` names are only the internal lookup the register answers through. They stay unset until a measurement shows a heap bound that no search trips on the default workloads. A bound too small for a node's pinned files makes its searches fail with an I/O error, and the register is cluster-wide, so set it from a measured peak.

## Review

Two independent reviews (2026-12-07): one approved; one approved with conditions (run the gate; a test showing the bound enforced; a warning when a value is raised to the floor). The floor edge is now tested. The enforcement test (AC-6), the warning and the `_nodes/stats` counters were added after.
