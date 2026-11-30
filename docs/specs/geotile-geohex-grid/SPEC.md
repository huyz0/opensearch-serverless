# geotile_grid and geohex_grid aggregations

## Serves

[Geospatial](../geospatial/SPEC.md) slice 4, AC-4: the two grid aggregations that sit beside `geohash_grid`. The generic grid (parse, collect, reduce, render, `size`, `shard_size`, `bounds`, sub-aggregations) is that slice's; this spec is the per-kind part and the replay of the stock recording.

## Change

Two cell functions behind the generic grid, one file each in `oss-reader`'s `aggs/bucket`:

- `geo_cell_tile.rs` (`geotile_grid`): the tile of a point as `GeoTileUtils.longEncode` computes it, `zoom/x/y` as the key, precision 0 to 29, default 7. The long keeps the zoom in bits 58 to 63, x in 29 to 57 and y in 0 to 28, as Java does, so the shard partials sort and merge by the same number.
- `geo_cell_hex.rs` (`geohex_grid`): the H3 cell of a point at a resolution, the 15 lower-case hex digits of the index as the key, precision 0 to 15, default 5. The cell comes from the `h3o` crate (BSD-3-Clause, no unsafe, `default-features = false`), pinned in `Cargo.lock`; its cells equal the recorded stock keys.

Both take the point as the doc value holds it (the decoded 32-bit lat and lon), so a point the index stored one quantum off a tile edge lands where stock puts it. A document with several points counts once per distinct cell. `bounds` is a test of the point, not the cell, and is the generic grid's.

Not here: `geohash_grid`, `geo_distance`, `missing` on a grid beyond what the generic grid serves, shapes (`geo_shape` fields are not mapped yet).

## Acceptance criteria

- AC-1: a precision is read as Java reads it: an integer, a whole-valued or fractional number (2.5 is 2) or a numeric string; text gives the `number_format_exception` cause `For input string: "..."`; outside 0 to 29 (tile) or 0 to 15 (hex) gives the recorded `illegal_argument_exception` text (`Invalid geotile_grid precision of 100. Must be between 0 and 29.`, `Invalid precision of 100 . Must be between 0 and 15.`); the defaults are 7 and 5.
- AC-2: over the 24-document corpus of `fixtures/compat/geo/aggs-geo.json`, the tile cell of every document's points at precisions 0 to 29 gives the keys and counts the stock server recorded, including the poles (latitude clipped to the first and last row), the date line, a point on x = -180 and multi-point documents.
- AC-3: the same for the hex cell at precisions 0 to 15, key text and counts.
- AC-4: every recorded `geotile_grid` and `geohex_grid` step (aggs-geo.json) replays against an assembled node to the recorded body: size, shard_size, bounds forms, queries, empty and unmapped, sub-aggregations, `meta`, `missing` and each refusal text. Not replayed, as for `geohash_grid`: a `geo_bounds` under a bucket and a grid under a `terms`. A search with a `geohex_grid` among its aggregations does not report `terminated_early` (stock does not), where every other grid does.
- AC-5: shard answers of any grid kind merge to the one-shard answer, equal keys adding their counts: the generic grid's reduce, which the kind does not touch.

## Test plan

AC-1: unit tests per kind in `geo_cell_tile_tests.rs`, `geo_cell_hex_tests.rs`, each message from the recording. AC-2 and AC-3: unit tests that read the recording (`fixtures/compat/geo/aggs-geo.json`) and compute every step's cells from the corpus; they fail first against a stub that returns zero. AC-4: `crates/compat/tests/node_cluster/geo.rs` replays the steps of each kind. AC-5: `geo_grid_tests.rs`.

## S3 request budget

None beyond the search's own: LIST 0, HEAD 0, PUT 0. A grid adds no blob request; memory is the generic grid's bucket count under `search.max_buckets`.

## Switch

None: the aggregations were refused before.

## Risks

`h3o` is a new dependency (ADR 0002: the writing thread's choice). Its cell for a point on a cell edge could differ from Java's port of H3 by one cell; the recording holds 24 points over 16 resolutions and all agree, which is evidence and not proof. Tile `y` at the poles depends on `log(0)` giving infinity, which Rust and Java agree on.
