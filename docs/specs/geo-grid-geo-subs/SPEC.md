# geo_centroid and geo_bounds under a grid

## Serves

A Coordinate map in Dashboards sends a `geotile_grid` (or `geohash_grid`) with a `geo_centroid` under it, so each cell's marker sits on the mean of its points. This node refused a `geo_centroid` or `geo_bounds` under a grid, though it served them under `terms`, `range`, `filters` and the other buckets.

## Change

The parse rule `sub_rules::geo_under` now accepts `geohash_grid`, `geotile_grid` and `geohex_grid` as parents. Grids already collect their sub-aggregations through the same per-owning-bucket path as a keyword `terms` (`keyword_subs::sub_values`), which reads the engine's `AggNode::GeoPoints` states, so collection, reduce and rendering are unchanged.

Each bucket reserves its geo state: a `GeoState` is larger than the scalar `MetricState` every sub-aggregation's bucket already reserves, and the difference is added for a `geo_centroid` or `geo_bounds` under any bucket (`sketch_subs::bucket_bytes`). That also corrects the reservation under the parents already served.

No blob request is added; the CPU is the engine's per-point state update, as under a `terms`.

## Acceptance criteria

- AC-1: under each grid, each cell answers the `geo_centroid` and `geo_bounds` of its own points, equal to a top-level search for those documents alone.
- AC-2: each cell reserves a geo state's bytes past a scalar metric's.
- AC-3: over three shards, each cell's centroid, count and bounds equal an oracle computed from the indexed points.
