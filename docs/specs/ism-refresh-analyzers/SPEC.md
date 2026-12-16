# Spec: ISM refresh of search analyzers

Compat gap ISM-16: `POST /_plugins/_refresh_search_analyzers/{index}` was 404. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/ism-refresh.json` (recorder `ism_refresh.py`).

## Decision

The route reloads an index's updateable search analyzers (synonym filters read from files). This node builds no analyzer from a file or an updateable filter, so there is nothing to reload; the route answers for each index named, with `refreshed_analyzers` empty, which is the plugin's own answer for an index with no updateable analyzer. This rests on no analyzer this node builds reading a file or being updateable (custom analyzers take inline lists only, [custom-analyzers](../custom-analyzers/SPEC.md)) and on `index.analysis.*` being final: a later change that adds updateable or file-backed analyzers must change this route in the same change. It never reports an analyzer as refreshed that it did not reload. Cost: one descriptor read for each name (plus the alias register for a name with no index record), no write.

## Acceptance criteria

- AC-1: `POST /_plugins/_refresh_search_analyzers/{index}` (and `/_opendistro/...`) answers `{_shards:{total,successful,failed}, successful_refresh_details:[{index, refreshed_analyzers:[]}]}`, `total` being the primary shards of the indices named; an alias stands for its members, each once.
- AC-2: an unknown index is 404 `index_not_found_exception` (any one of several); no index is 400 `Missing indices`.
- AC-3: a wildcard or `_all` is refused 400, as every ISM target.

## Gaps

- Stock counts every shard copy in `_shards`; this node keeps no replica (`number_of_replicas` reads 0), so it counts primaries.
- Stock lists `refreshed_analyzers` for an index whose analyzers use an updateable filter; no such analyzer exists here.
- Stock answers a wildcard; here it is refused (the project keeps wildcard patterns refused).
- Stock lists the indices in an internal order; here, the order named.
