# Prometheus metrics

## Serves

Roadmap R15.5 (no Prometheus metrics); the cost guardrails of the plan ("per-request blob cost", request counters). After [store-usage-wiring](../store-usage-wiring/SPEC.md), whose ledger it reads. OpenSearch's prometheus-exporter plugin serves `GET /_prometheus/metrics`; this node serves the same path with its own families.

## Change

`GET /_prometheus/metrics` answers the Prometheus text format (`text/plain; version=0.0.4; charset=utf-8`) for one node, from counters the node already keeps; the only count on a request path is the request counters' two atomic adds.

- `oss_s3_requests_total{op}` counter, one sample for each of `get`, `get_range`, `head`, `put`, `copy`, `list`, `delete`: the ledger's totals over every index and `_node` and `_other` (the ledger keeps thousandths of a request, written as decimals).
- `oss_s3_bytes_total{direction="read"|"written"}` counter.
- `oss_s3_cost_units_total` counter: PUT-priced units, a GET counting 0.08, as the usage route reports.
- `oss_memory_pool_limit_bytes{pool}` and `oss_memory_pool_in_use_bytes{pool}` gauges for each pool of the memory budget.
- `oss_search_slots_*` and `oss_search_queue_*`, when the search gate and the queue are on: the report's fields as gauges (`in_use`, `waiting`, `parked`, `running`) and counters (`admitted`, `waited`, `past_wait`, `overflow_full`, `overflow_cap`, `deferred`, `resumed`, `refused`, `expired`, `dropped`).
- `oss_process_*` and `oss_os_*`, from `/proc` at scrape time: `oss_process_cpu_seconds_total` (counter), `oss_process_resident_memory_bytes`, `oss_process_virtual_memory_bytes`, `oss_process_open_fds`, `oss_process_max_fds`, `oss_process_threads`, `oss_os_memory_total_bytes`, `oss_os_memory_available_bytes`, `oss_os_load_average{window="1m"|"5m"|"15m"}` (gauges) and `oss_node_uptime_seconds_total`. They describe this node alone, so the series count is the same on any cluster size; a reader that cannot be read answers zero, as `_nodes/stats` does.

Every family has `# HELP` and `# TYPE` lines, and a label value is escaped as the format asks. The route needs the usage ledger (`serverless.store_usage`'s metering, on by default as the usage route is); a node without one does not register it. It is admin-only like `/_serverless/usage`. A scrape holds no lock a request path takes and reads atomics only; its cost is one pass over the ledger's lines, bounded by the ledger limit.

Cluster status is not here (a gauge would need the cluster's heads read on every scrape; use `_cluster/health`), nor JVM, garbage-collection or circuit-breaker families (this process has no JVM; its memory pools are above). Request counters and the duration histogram are in [request-counters](../request-counters/SPEC.md). Not here: per-index labels (the usage route has them; a label per index would make the series count scale with indices), and node-stats families other than the above.

## Acceptance criteria

- AC-1: the body has the content type `text/plain; version=0.0.4; charset=utf-8` and, for every family, a `# HELP` and a `# TYPE` line before its samples, each sample line `name{labels} value` with a finite decimal value.
- AC-2: after a known sequence of metered requests, `oss_s3_requests_total` has one sample for each op with the ledger's total, `oss_s3_bytes_total` the bytes moved, and `oss_s3_cost_units_total` the usage route's sum.
- AC-3: each memory pool has a limit and an in-use sample, and a reservation held raises `in_use` for its pool only.
- AC-4: the search gate and queue families appear only when they are on.
- AC-5: a node with no ledger does not register the route; the route is admin-only under the security rules.
- AC-6: a scrape makes no blob request.
- AC-7: the process, host and uptime families are present, finite, and the uptime is the clock minus the start; on Linux the resident memory and open descriptors are above zero.
- AC-8: a search or get is told apart by where its data came from: `memory` (no store read), `store` (a held shard read the store) or `cold_open` (the request opened a shard), in `oss_request_source_total`.
- AC-9: a search that fanned out over shards adds its coordination (before the fan-out), shard wait (the fan-out) and reduce (after) to `oss_request_phase_seconds` for its source, and the part of the coordination spent in store calls to `oss_request_coordinate_store_seconds_total`; one that did not fan out adds none.
- AC-10: the thread time spent in store calls, in a shard, in opening one and in rechecking one, and the store reads and bytes, are added per kind and source, from the request's own tally; a request that asked for the cost header reads the same tally.

## Test plan

- AC-1 to AC-3: `crates/node/tests/it/metrics_route.rs`, over the same ledger rig as `usage_route.rs`; AC-1's grammar check is a small line parser in the test.
- AC-4: the same file with and without the gate.
- AC-5: the authz table test (every registered route has a row) and a boot test.
- AC-6: the ledger's total before and after a scrape.
- AC-8, AC-9: `a_cold_then_a_warm_search_are_told_apart` (`crates/node/tests/it/search_time_split.rs`, a booted node on the emulator) and the renderer's unit tests in `crates/node/src/request_breakdown.rs`.
- AC-10: the tally's unit tests in `crates/blob/src/cost.rs` and `a_get_that_never_fanned_out_has_no_phases_but_has_its_parts`.
- Evidence, not a gate: `search_time_split.rs`'s ignored measurements.
- AC-7: `the_process_and_host_gauges_come_from_this_node` and a unit test of the renderer in `crates/node/src/process_metrics.rs`.

## S3 request budget

Unchanged: a scrape reads memory only. No timer, no background job. A search or get adds no store request: it keeps one small counter set for its life, two clock readings around each store call and each shard query, and a few relaxed adds when it ends.

## Switch

None: a read-only route over existing counters has no downside to switch off.

## Risks

The ledger's totals are in thousandths because of shared requests; a counter that is a decimal is valid in the format, and a scraper's `rate()` is unaffected. A new family name is a contract once dashboards use it: names are `oss_` prefixed and units in the name.
