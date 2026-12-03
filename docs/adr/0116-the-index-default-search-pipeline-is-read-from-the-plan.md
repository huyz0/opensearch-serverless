# 0116: The index default search pipeline is read from the plan

**Status:** Accepted after two independent reviews, 2026-12-03 (subagents briefed with the diff and the goal, not the author's reasoning; both found the extra open before pruning and the refused-request cost, which are fixed).

## Context

With search pipelines installed, a `_search` of a named index that names no pipeline read `index.search.default_pipeline` by opening shard 0 before the search planned its shards. Measured with the budget tests of this change on the emulator (provisional): a cold search over three shards cost 9 requests instead of 7, and a search routed away from shard 0 cost 6 instead of 3, because shard 0 was opened though the search never read it. That cost made flipping pipelines on by default a per-index charge.

## Decision

1. A search that reads the default plans first, then takes the setting from, in order: a visited shard open here, shard 0 open here, the descriptor the plan read, or shard 0 opened once, as before (it stays open). Every shard of an index holds the same settings.
2. A search that names its pipeline, carries a point in time, or runs on a node without pipelines keeps the old order, so a refused request reads nothing.
3. `_msearch` items and `_count` keep their lookup.

## Consequences

- No request or open is added; the two cases above fall to the cost of a search without pipelines. The residual is one open of shard 0 per index per open residency, when the plan holds only a kept shape and no shard is open; no per-search request.
- The setting is as stale as the cached open or descriptor, as before.
- Flipping pipelines on by default still waits on moving the switch to a cluster setting.
