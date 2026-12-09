# Pruning digest: geo_point bounds

## Serves

[prune-field-bounds](../prune-field-bounds/SPEC.md) and [search-shard-pruning](../search-shard-pruning/SPEC.md) (ADR 0109). The digest rules a cold shard out for a numeric or date range and, since field bounds, a keyword or absent field. A `geo_distance` or `geo_bounding_box` filter ("within 5 km of here", the usual tenant-local geo search) is not covered, so every shard still pays its cold open. This adds the bounding box of a `geo_point` field.

## Change

1. **Manifest `field_bounds.geo`**: per `geo_point` field, `"name":[lat_min,lat_max,lon_min,lon_max]`, four signed 32-bit ints in Lucene's `LatLonPoint` sortable encoding (what the point query compares). Source: each segment's `.kdm` root bounds (`PointsField` with `num_dims == 2`, `num_index_dims == 2`, `bytes_per_dim == 4`; lat at bytes 0..4, lon at 4..8), already parsed by `points_reader()` (no extra read). The commit's box is the per-dimension min of the mins and max of the maxes over every segment, so it covers every document of the commit's segments, deleted ones included. A segment of the field whose shape or bounds are unusable spoils the field for the whole commit (as keyword `Folding.spoiled`): the field gets no entry (a "maybe"), never a box from the other segments only. Longitude is a plain range, never wrapped: a field spanning the dateline has a wide box, which prunes less. A field with no points in any segment, a non-geo 2-D field and a `geo_shape` field (7 dimensions) get no entry. `geo_point` is not added to `absent`.
   - Budget, separate from the existing 2,048-byte keyword/absent cap, which does not change: at most `MAX_GEO_FIELDS` = 8 fields and `MAX_GEO_BYTES` = 1,024 bytes of entries (each `"name":[a,b,c,d]` costs `json_len(name)` + 2 + 4 x 12 + 7 at most); past either, fields are dropped whole in name order (a long-named field is a "maybe"). `is_empty` counts geo; `union` keeps a field only when both sides have it (box union); `write_json` emits `geo` only when non-empty, so a manifest without geo is written byte for byte as before.
2. **Judge** (`oss-reader::prune_judge_geo`, called from `clause_excludes`'s `Extended(Document(..))` arm), `MUST`/`FILTER` paths only, only when the clause has no `filter` and no `fallback`. The query is reached by `AsAnyQuery` downcast of the dereferenced `Arc`/`Box` (not of the pointer), and the field name is taken from the lowered query:
   - `document::PointRangeQuery` with `num_dims == 2`, `bytes_per_dim == 4`: excludes when in either dimension `upper < min` or `lower > max`. `ConstantScoreBoolean { must: false }` (dateline box): excludes when every clause does; `must: true`: when any does. Any other clause or shape is a "maybe".
   - `LatLonPointDistanceQuery`: the box is recomputed exactly as the engine's `weight` does (`Rectangle::from_point_distance`, `encode_latitude`, `encode_longitude`), which is the filter the query itself applies before its distance predicate, so no match lies outside it; across the dateline it is the two longitude ranges `[i32::MIN, enc(max_lon)]` and `[enc(min_lon), i32::MAX]`. The box is judged as above; no extra step is added (a randomized test checks every matching point lies inside it).
   - `geo_polygon`, `geo_shape`, `distance_feature`, sorts, aggregations: "maybe". Engine `MatchNoDocs` already excludes. A geo_bounding_box or geo_distance on a `geo_shape` field lowers elsewhere and is a "maybe".
3. **Writer**: computed in `digest.rs`'s segment loop beside the numeric points (a new `geo_bounds.rs`), written always; judging stays behind `serverless.search.prune.enabled`.

## Acceptance criteria

- AC-1: the manifest encodes and parses `geo` (round trip); a manifest without it, with unknown keys, or a field whose min exceeds its max in either dimension parses without that field; a manifest without geo is written byte for byte as before; `union` keeps a field only when both sides bound it; a geo-only commit's bounds are written.
- AC-2: a Rust writer's manifest carries for a `geo_point` field the box over every segment; deletes without a merge never narrow it; after a merge it equals the surviving segments' box; a mixed commit where one segment's bounds are unusable has no entry; a field with no points, a non-geo 2-D field (`integer_range`) and a `geo_shape` field have none.
- AC-3: judging through the real lowering: bounding box and distance disjoint from the box exclude, overlapping or touching ones do not; a dateline box excludes only when both halves miss; a distance across the dateline and one reaching a pole are judged by the engine's own ranges; a point on a quantised edge is never excluded; `should` and `must_not` never exclude; polygon, shape, a field without an entry, a clause with a filter or fallback and a lowering error are a "maybe"; `must: true` and `must: false` booleans as above.
- AC-4: with `serverless.search.prune.enabled` on and under the sibling's verified-digest and quiet-head rules, an alias over N single-shard indexes whose `geo_distance` filter reaches one index's points opens one shard and reports `skipped` N-1; hits equal the switch-off answer.
- AC-5: a manifest written before this change parses and is judged as before.
- AC-6: measured: the pruned search spends the numeric prune row of `docs/request-budgets.md` exactly; the manifest of an index with 8 geo fields grows by the exact bytes stated in VERIFIED, never past 1,024.

## S3 request budget

GET, PUT, LIST, HEAD: none new. The register carries up to 1 KiB more, read where it already was. Saved: a pruned cold shard avoids its opening reads (the head GET stays). CPU: at publish one comparison per segment per geo field of parsed metadata; at judge four integer comparisons per clause.

## Memory and switch

At most 1 KiB more per cached digest in the existing bounded cache. No new switch.

## Risks

A box too narrow prunes a shard wrongly: it is the union over every segment, deleted documents included, from the same root bounds as the numeric digest. A distance box too small would too: it is the engine's own `fromPointDistance`, which Lucene uses as its own conservative filter, then widened by one encoded step on each side. Points at the poles or on the dateline are covered by the plain range over encoded ints.
