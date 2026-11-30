# Reader: the `geo_distance` aggregation

## Serves

Slice 4b of [geospatial](../geospatial/SPEC.md) (AC-4), roadmap R10.2: OpenSearch's `geo_distance` bucket aggregation over a `geo_point` field, as the stock recording `fixtures/compat/geo/aggs-geo.json` shows it. REST matches OpenSearch (I-13).

## Change

`oss-reader` parses `geo_distance` as `GeoDistanceAggregationBuilder`'s `ObjectParser` does (`field`, `missing`, `origin` and its aliases `center`, `point`, `por`, `unit`, `distance_type`, `keyed`, `ranges`), counts each document in every range holding one of its distances from the origin in the unit asked for, and writes it as `InternalGeoDistance` (a `range`'s buckets: `key`, `from`, `to`, `doc_count`).

It reuses the `range` aggregation whole: ranges, reduce, sub-aggregations, bucket limit and rendering are `range`'s ([range-agg](../range-agg/SPEC.md), [fixed-bucket-subs](../fixed-bucket-subs/SPEC.md)). What is new is the values: the engine's `range` node reads a values source in place of a field, here each document's distances (`OpenSearchGeoDistanceSort::distances`, the haversine or plane distance the `_geo_distance` sort uses, divided by the unit's metres), so no change to lucene-rust.

Differences from `range`, each as stock answers: an open lower bound is written `from: 0.0` and keyed `*`; `ranges` missing or empty fails the shard ("No [ranges] specified for the [name] aggregation"), not the parse; a missing `origin` fails the parse ("Aggregation [name] must define an [origin]."); a document with no point is measured at `missing` when given.

It also lets a `geo_centroid` or `geo_bounds` run as a sub-aggregation of a keyword `terms`, `range`, `date_range`, `geo_distance`, `filters`, `filter`, `missing` or `global` (the engine's geo node already keeps a state a bucket); the grid aggregations take the same path when they land. A geo metric under a `histogram`, `composite` or `nested` stays refused.

Not in this change: `missing` on a `geo_centroid` or `geo_bounds` (needs an engine change), `value_type`, `format` and `script` (refused as not served).

## Acceptance criteria

- AC-1: every stock step `geo_distance agg*` of the recording replays equal through an assembled node: origin as object, string, array, geohash and WKT; `unit` `km` and `mi`; `keyed`; named ranges; `distance_type` `plane`; overlapping ranges; a range with no bounds; the poles and the date line; `missing`; a multi-valued document; no match; an unmapped field; every refusal in the recording (bad `unit`, `distance_type`, `origin`, no `field`, no `origin`, no `ranges`, a keyword field, an unknown parameter).
- AC-2: sub-aggregations of a `geo_distance` run over each range's documents, a `sum` of a number field and a `geo_centroid` alike (the recording's `with sub-aggregations` step); a `geo_bounds` and a `geo_centroid` under a keyword `terms` and a `filter` replay equal (steps `geo_bounds under terms`, `geo_bounds under a filter`, `geo_centroid under terms`).
- AC-3: `typed_keys` writes `geo_distance#name`.
- AC-5: a forwarded search carries a `geo_distance` (origin, ranges, `keyed`, distance type, unit) as `GeoDistanceAggregationBuilder.innerWriteTo` writes it, and answers it as an `InternalGeoDistance` (the range layout under the name `geo_distance`) with generated keys such as `*-50.0`.
- AC-4: shard results of several shards reduce to the one-shard answer.

## Test plan

The parse and the distance values: unit tests in `aggs/bucket/geo_distance_tests.rs` (origin forms, unit, aliases, refusals), a segment test of the values source against a haversine oracle. AC-1 to AC-3: the stock replay in `crates/compat/tests/node_cluster/geo.rs`. AC-4: the `range` reduce tests already cover the result type; one added case for a geo flag.

## S3 request budget

Unchanged: the distances are read from the field's doc values through the page cache like any numeric aggregation. LIST 0, HEAD 0, PUT 0; idle indices make none.

## Switch

None: a `geo_distance` aggregation was refused before, and a request without one is unchanged.

## Risks

`SloppyMath.haversinMeters` and the plane distance are held by the engine's own port; a one-ulp difference could move a document across a range edge that sits exactly on a distance. `missing` is packed as a doc value is, so a missing point is quantised to the encoding's 1e-7 degree.
