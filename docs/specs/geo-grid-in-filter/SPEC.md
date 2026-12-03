# Grid aggregation inside a filter

## Serves

A map visualization in OpenSearch Dashboards wraps its grid in a `filter` on the map's bounds: `{"filter_agg":{"filter":{"geo_bounding_box":...},"aggs":{"2":{"geohash_grid":...,"aggs":{"3":{"geo_centroid":...}}}}}}`. It was refused with "a [geohash_grid] sub-aggregation of a [filter] aggregation is not supported by this node yet", so coordinate maps showed nothing.

## Change

`GeoGridAggregator` under a `FilterAggregator` at OpenSearch 3.10.0, for a single-bucket parent at the top level:

- A `geohash_grid`, `geotile_grid` or `geohex_grid` may sit under a top-level `filter`, `global` or `missing`. Its cells and their sub-aggregations are those of the parent's documents, built by the same engine node as a top-level grid under the parent's one bucket, and the result is written inside the parent's bucket.
- Each shard's grid reduces cell for cell with the parent's bucket, as a top-level grid does.
- The reservation counts the grid's cells (as before, with its own state) and now its cells' sub-aggregations, one set a cell, as a top-level grid's are counted.
- A grid deeper than that, or under a parent of several buckets (`filters`, `range`, `terms`), stays refused as not supported yet.

## Acceptance criteria

- AC-1: a grid inside a top-level `filter` writes the same cells and sub-aggregations as the same grid at the top level with the filter as the query; inside a `global` it sees every document and inside a `missing` the query's.
- AC-2: two shards' results reduce cell for cell.
- AC-3: the reservation of a grid under a `filter` includes its cells' sub-aggregations.
- AC-4: a grid under a `filter` under a `terms`, or under a `range` or `filters`, is refused as not supported.

## Test plan

`crates/reader/src/aggs/bucket/geo_grid_filter_tests.rs`, on a real index of four segments.

## S3 request budget

None: the grid reads doc values of segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

As a top-level grid: at most `shard_size` cells (the engine counts every key against the bucket limit), and one set of sub-aggregation states a cell, reserved before the search runs. One pass over the matches, as the top-level grid makes.

## Switch

None: the shape was refused before.

## Risks

None known beyond the refused shapes listed above.
