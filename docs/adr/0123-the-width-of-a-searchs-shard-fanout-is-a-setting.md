# 0123: The width of a search's shard fan-out is a setting, default unchanged

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and four options (leave as is, a setting, a node-wide worker pool, parallel `_msearch`), not the author's choice. Both returned: add the setting with the default at 8, no pool yet, measure before any default changes, `_msearch` last.

## Context

A search over N shards asks them with `fanout::run` at a width fixed at 8, in waves, so a wide cold index pays about `ceil(shards / 8)` times one shard's latency (estimated from the code, not measured). The width also multiplies worker threads, in-flight blob reads and request buffers, so a default change needs data.

## Decision

1. `serverless.search.fanout.shards` is a dynamic node setting, default 16 (8 before 2026-12-05), 1 to 64. At the default nothing changes.
2. `fanout::run` carries the caller's whole request scope to its helpers, so a splitting scope is not lost.
3. No node-wide pool: nested fan-outs would need every caller to keep working itself (the current design does), and the benefit is unproven. No change to the default and no parallel `_msearch` until the measurement in the [spec](../specs/search-fanout-setting/SPEC.md) is made.

## Consequences

The same calls are made at every width, so the request count and the bill are unchanged. A larger width costs threads and memory per search, which the setting lets an operator trade against latency. The registry row is the only default this adds.
