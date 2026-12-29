# Shard modes: create a fixed or adaptive index and route by its units

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md), slice 1: a Rust node creates and routes an index with `index.serverless.shard_mode` exactly as the Java shell does, so a mixed fleet agrees on where every document of such an index lives. Builds on [routing](../routing/SPEC.md).

## Change

- `oss-cluster::routing` gains `IndexRouting`, an owned routing of one index built from what its descriptor holds (shard count, `index.routing_partition_size`, `index.number_of_routing_shards`, the `unit_layout` bytes): the shard a document goes to, the shards a routed search visits, and the live shards a fan-out visits (the layout's live unit ids ascending, or `0..number_of_shards`).
- Create (`PUT /{index}`) accepts `index.serverless.shard_mode` with the Java's values (`fixed`, `adaptive`, trimmed, any case) and refuses any other value with the Java's 400 and message. The mode is not a stored setting: the descriptor gets `UnitLayout::initial(mode, declared)` as `unit_layout` and `number_of_shards` = the layout's slots (1 for adaptive, the declared count for fixed), as the Java's `withLayout`. A moded index is never bucketed. A mode with `index.routing_partition_size` past 1 is refused (400), since a unit layout has no partitions.
- The writer's `IndexInfo` carries the layout, so bulk, single-document writes, update, `GET`, `_source`, `mget` and by-query route a moded index by its units.
- Fan-outs visit live shards: search, count and msearch (`shard_plan`, reading the layout from the descriptor the search already opens), routed search (one unit per routing value), refresh, health, rollover's document count, by-query plans, k-NN training samples, k-NN warmup and cache clearing, and the document-level alerting monitor's walk. An index delete still purges every slot, retired units included: their blobs go too.
- `GET /{index}` and `_cat/indices` already show the declared count and mode (`index_route/get.rs`); unchanged.
- Not changed: no split runs (slices 2 to 4). An index without a mode routes as before. Stock export of a moded index is not changed here (it is listed for slice 3, where retired units first exist). A search learns the layout by opening unit 0, which an adaptive index always has until a split retires it and the janitor reclaims it; slice 3 changes that before any unit is retired.

## Acceptance criteria

- AC-1: `IndexRouting` built from each recorded layout of `fixtures/routing/` routes each of the 10,000 recorded ids to the Java's unit, and its live shards equal the layout's unit ids; built with no layout it equals `DocumentRouting::legacy_scaled` for the twelve legacy pairs.
- AC-2: `PUT` with `index.serverless.shard_mode` `adaptive` and 5 shards, and `fixed` (written ` Fixed `) with 3, are created and `GET _settings` shows each mode and declared count as the Java does; `bogus` is refused 400 `illegal_argument_exception` with `[index.serverless.shard_mode] must be [fixed] or [adaptive], got [bogus]`; the mode with a partition size of 2 is refused 400; neither refused index exists. An adaptive index of 4 declared shards is one unit: every document is in unit 0, refresh reports one shard, and only unit 0 has a head.
- AC-3: in a fixed index of 3 shards, 300 documents written by bulk and by single `PUT` land in the shard the layout names for each id (and for each routing value when one is given), and `GET` of each finds it; with routing shards the legacy function would pick a different shard for at least one id in the sample (the test proves it routes by units, not by core).
- AC-4: a search, a count and a routed search of an adaptive index whose descriptor holds a split layout (units 1 and 2 live, 0 retired with documents still published) visit only units 1 and 2: a total of 4 rather than 6, `_shards.total` 2, no hit from unit 0, and each routing value only its own unit.
- AC-5: `IndexInfo::live_shards` and `IndexRouting::live_of`, which refresh, health, rollover, by-query, k-NN training and alerting iterate, list only a layout's live units. These call sites are held at the unit level here; slice 3's end-to-end split test covers them over a real retired unit.

## Test plan

- AC-1: `crates/cluster/tests/it/routing/index_routing.rs` over the recorded fixtures; fails if a mode index fell back to the legacy function or a retired unit were listed.
- AC-2, AC-3: `crates/node/tests/it/shard_modes.rs`, one real node over the emulator through REST; the layout bytes are `UnitLayout::initial(..).to_record()`, which AC-3 of [routing](../routing/SPEC.md) holds equal to the Java's.
- AC-4: `crates/node/tests/it/shard_mode_fanout.rs`, a split layout written into a recorded index's descriptor with its documents copied into all three slots.
- AC-5: unit tests beside `IndexInfo` and `IndexRouting`. They fail if the helpers list a retired unit; they do not catch a call site that bypasses them (slice 3 does).
- Mutants over the diff.

## S3 request budget

| Operation | Requests |
|---|---|
| route a document, plan a fan-out | 0 (the layout comes with the descriptor each path already reads) |
| create a moded index | unchanged (one descriptor create; no bucket join) |

## Switch

None: a port that makes no request and changes no index without a mode. Without it Rust nodes misroute documents of a Java-created moded index, so there is nothing to keep behind a switch.

## Risks

- A path left on `0..number_of_shards` would, after a split, read the retired parent and double every document. AC-4 and AC-5 write a split layout and count; the `0..shards` loops are listed above and each is moved to `IndexRouting::live_shards`.
- The Java has the split mover, so a Java node could hand Rust an index whose unit 0 is retired. Searches learn the layout by opening unit 0, which works while its commit is still in the store (the janitor reclaims a retired unit's blobs only after a takeover bumps its term); once reclaimed, a Rust search of that index fails. Nothing in the Java triggers a split today, and slice 3 reads the layout from the descriptor alone before Rust retires any unit.
- Parsing the layout on every write would cost CPU: `IndexInfo` is built once per descriptor read, already cached by the routes, and holds the parsed layout in an `Arc`.
