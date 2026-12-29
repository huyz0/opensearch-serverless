# `_cluster/state` from the leases and the descriptors

## Serves

The stock compatibility sweep (2026-12-02): Curator reads `_cluster/state/metadata/{indices}` for each index's state, creation date and aliases; ops UIs and scripts call the bare form or `nodes`, `routing_table` and `blocks`. It answered 404.

## Change

- `GET /_cluster/state`, `GET /_cluster/state/{metric}` and `GET /_cluster/state/{metric}/{indices}` answer stock's metrics (`ClusterState.Metric`): `version`, `master_node`, `cluster_manager_node`, `blocks`, `nodes`, `metadata`, `routing_table`, `routing_nodes` and `customs`. No metric, or `_all`, is every one; a name stock does not know is left out, as stock's `parseString(..., true)` leaves it. `cluster_name` and `cluster_uuid` are always drawn.
- No single state is published here: `version` is stock's unknown `-1`, `state_uuid` and `cluster_uuid` are `_na_` (as `GET /` says), and `master_node` and `cluster_manager_node` are `null`, as `_cat/cluster_manager` draws no manager.
- `nodes` is each live lease as stock's `DiscoveryNode` writes it: `name`, `ephemeral_id`, `transport_address`, `attributes` (the zone). It is the membership's last refresh, no request.
- `metadata`, `blocks` and `routing_table` read the indices `{indices}` stands for as `_cat/indices` resolves a name: a name, a comma list, a trailing-`*` prefix under the shared 1,000-match cap, an alias's members; absent or `_all` is `*`. A missing name is skipped, as stock's lenient default skips it; with `ignore_unavailable=false` it is 404.
  - `metadata.indices.{name}`: `mapping_version`, `settings_version`, `state` (`open`), `settings` as `GET /{index}` renders them (nested, or flat with `flat_settings`), `mappings` under `_doc` (`{}` when none), and `aliases`: each alias the descriptor's hints name, read once a request and kept only while it still names the index.
  - `blocks.indices.{name}`: the `index.blocks.read_only`, `read`, `write`, `metadata` and `read_only_allow_delete` blocks the settings hold, with stock's ids, descriptions and levels.
  - `routing_table.indices.{name}.shards`: each live shard (`IndexRouting::live_of`) one `STARTED` primary on no node, as `_cat/shards` draws it.
- `routing_nodes` is `{"unassigned":[],"nodes":{}}`: no node owns a shard. `customs` adds nothing.
- `wait_for_metadata_version` and `wait_for_timeout` are 400: there is no version to wait for. `local`, `master_timeout`, `cluster_manager_timeout`, `allow_no_indices` and `expand_wildcards` are accepted and have one answer here; any other parameter is 400.
- Past 5,000 shards a request drawing `routing_table` is 400 `too_many_shards`; past 32 MiB of index sections any answer is 400 `cluster_state_too_large`, never answered short. A refusal ends the reads: no descriptor after the one past the bound is read.
- With security on, the routes are `all_access`, as ADR 0051 lists `_cluster/state`.

Decided by two independent design reviews, which agreed: serve all three forms from the leases and the descriptors, never read a shard, and read the descriptors only for the metrics that draw indices. Where they differed on a detail: `version` is `-1`, stock's own unknown value (one review proposed `0`); the wait parameters are 400 (one proposed 501); invented fields (`primary_terms`, `in_sync_allocations`, templates) are left out rather than stubbed. Unknown metrics follow stock (both reviews proposed 400, but stock ignores them). No switch: the old answer was a 404, and the bare form costs what bare `_cat/indices` costs plus one GET an alias.

## Acceptance criteria

- AC-1: `version`, `master_node`, `cluster_manager_node`, `nodes` and `routing_nodes` answer as above with no store request; an unknown metric is left out with no request.
- AC-2: `metadata`, `blocks` and `routing_table` of a named index draw its settings (nested and flat), mapping under `_doc`, live aliases (a stale hint left out), its write block, and a started primary a live shard, at a GET for the descriptor and one for each hinted alias.
- AC-3: the bare form draws every metric over `*`: one LIST and a GET each matched name and each hinted alias (budget `cluster_state.bare.requests`); an alias in `{indices}` stands for its members.
- AC-4: the wait parameters and a non-trailing wildcard are 400 before any request; a missing name is skipped, and 404 with `ignore_unavailable=false`.
- AC-5: 5,000 shards answer; past them `routing_table` is refused after the LIST and the descriptors up to the one past the bound (budget `cluster_state.refused.requests`), while `metadata` of the same indices answers; an answer past its byte bound is refused.

## Tests

`crates/node/tests/it/cluster_state.rs` (AC-1 to AC-5); the metric parse in `crates/node/src/cluster_state_route.rs`.

## S3 request budget

The free metrics: none. With `metadata`, `blocks` or `routing_table`: one LIST a pattern, one descriptor GET an index, and with `metadata` one GET for each distinct alias the descriptors' hints name, read once a request (an alias a pattern also matched is read twice). Bounded by the 1,000-match cap. Nothing runs while no one asks.

## CPU and memory

Two 1 MiB buffers (descriptors, aliases), reserved against the request-body pool; the index sections and the alias memo are reserved by their capacity, in steps of at least 256 KiB, to at most 32 MiB, and sent as written rather than copied into one body. CPU is one settings parse and render an index.

## Risks

A tool that needs an elected manager (Curator's `master_only`) or keys shards by `node` sees `null` and skips or misreads them. A script that reads `templates` from `metadata` finds none.
