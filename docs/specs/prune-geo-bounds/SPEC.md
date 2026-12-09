# Pruning digest: geo_point bounds

## Serves

[prune-field-bounds](../prune-field-bounds/SPEC.md) and [search-shard-pruning](../search-shard-pruning/SPEC.md) (ADR 0109). The digest rules a cold shard out for a numeric or date range and, since field bounds, a keyword or absent field. A `geo_distance` or `geo_bounding_box` filter ("within 5 km of here", the usual tenant-local geo search) is not covered, so every shard still pays its cold open. This adds the bounding box of a `geo_point` field.

## Change

1. **Manifest `field_bounds.geo`**: per `geo_point` field, `{"lat":[min,max],"lon":[min,max]}`, four signed 32-bit ints in the field's encoded space (Lucene `LatLonPoint` sortable ints, what the point query compares). Source: each segment's `.kdm` root bounds for the field (two dimensions, 4 bytes each, `min_packed_value`/`max_packed_value`, already parsed when the segment opens: no extra read). The commit's box is the per-dimension min of the mins and max of the maxes over every segment, deleted documents included, so it only ever widens. A segment whose bounds are not 8 bytes, or a field whose points do not read, leaves the field out (a "maybe"). Longitude is bounded as a plain range, never wrapped: a field spanning the dateline has a wide box, which is sound and only prunes less.
   - Budget: at most 8 geo fields, each entry at most 128 bytes, 512 bytes together; past it fields are dropped whole, in name order. `MAX_FIELD_BOUNDS_BYTES` becomes 2,560 (2,048 + 512).
2. **Judge** (`oss-reader::prune_judge`), on `MUST`/`FILTER` paths only. Both query forms lower to an `Extended(Document(DocumentClause))` whose query is reachable by downcast (`AsAnyQuery`), no engine change:
   - `geo_bounding_box` (and a geo_shape-free rectangle) lowers to a two-dimension `document::PointRangeQuery`, or, across the dateline, a `ConstantScoreBoolean { must: false }` of two of them. A range query excludes when, in either dimension, its `[lower, upper]` does not meet the field's `[min, max]`; the boolean excludes when every clause does. A `must: true` boolean excludes when any clause does. A clause that is not one of these is a "maybe".
   - `geo_distance` lowers to `LatLonPointDistanceQuery`. Its box is `Rectangle::from_point_distance(lat, lon, radius_meters)`, encoded outward (min rounded down, max rounded up, one extra step to absorb the quantisation), and judged as the box above; the circle lies inside it.
   - `geo_polygon`, `geo_shape`, `distance_feature`, sorts and aggregations are "maybe". A query on a field with no `geo` entry is a "maybe".
3. **Writer** computes it with the other bounds in `digest.rs::bounds_of`, from the field infos it already walks: a field with `point_dimension_count == 2` and 4-byte dimensions that the mapping types `geo_point`. Written always, like the other bounds; judging stays behind `serverless.search.prune.enabled`.

## Acceptance criteria

- AC-1: the manifest encodes and parses `geo` (round trip, a key order either way); a manifest without it, with unknown keys, or a field whose min exceeds its max parses without bounds for that field; a manifest without any geo key is written byte for byte as before.
- AC-2: a Rust writer's manifest carries, for a `geo_point` field, the box over every segment's points, widened by a merge or a delete never narrowing it; a field with no points, or a non-geo two-dimension field, has no entry.
- AC-3: judging through the real lowering: a bounding box and a distance disjoint from the box exclude, one overlapping or touching it does not; a dateline-crossing box excludes only when both halves miss; a distance whose circle straddles a box edge by less than the quantisation step does not exclude; `should` and `must_not` never exclude; polygon, shape, an unbounded field and a lowering error are a "maybe".
- AC-4: with `serverless.search.prune.enabled` on, an alias over N single-shard indexes whose `geo_distance` filter reaches one index's points opens one shard and reports `skipped` N-1; hits equal the switch-off answer.
- AC-5: a manifest written before this change parses and is judged as before.
- AC-6: measured: no extra request of any kind; the manifest of an index with 8 geo fields grows by the exact bytes stated in VERIFIED and never past the budget.

## S3 request budget

GET, PUT, LIST, HEAD: none new. The register carries up to 512 bytes more, read where it already was. Saved: a pruned cold shard avoids its opening reads (the head GET stays). CPU: at publish one comparison per segment per geo field of parsed metadata; at judge four integer comparisons per clause.

## Memory and switch

At most 512 bytes more per cached digest in the existing bounded cache. No new switch.

## Risks

A box too narrow prunes a shard wrongly: it is the union over every segment, deleted documents included, from the same root bounds as the numeric digest. A distance box too small would too: it is the engine's own `fromPointDistance`, which Lucene uses as its own conservative filter, then widened by one encoded step on each side. Points at the poles or on the dateline are covered by the plain range over encoded ints.
