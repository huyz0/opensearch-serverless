# Query: `distance_feature`

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds a `distance_feature` query (`crates/reader/src/dsl/queries/distance_feature.rs`), ported from `DistanceFeatureQueryBuilder`'s parser and `doToQuery`, `DateFieldType.distanceFeatureQuery` and `GeoPointFieldType.distanceFeatureQuery` at OpenSearch 3.10.0. It matches every document with a value in the field and scores it `boost * pivot / (pivot + distance)` with the engine's `LongDistanceFeatureQuery` or `LatLonPointDistanceFeatureQuery`, which skip documents that can no longer compete through the field's points.

On a `date` field the origin is read as the field reads a date in a query (its text, with date math at the request's instant, rounded up) and the pivot as a time value; on a `geo_point` field the origin is a point (an object, an array or a string) and the pivot a distance. The test index's `geo_point` field now carries points beside its doc values, as the writer indexes one.

`rank_feature` is not in this change: the writer does not index `rank_feature` fields yet.

## Acceptance criteria

- AC-1: `field`, `origin` (a number, read as `longValue()`, a string, an object or an array), `pivot`, `boost` and `_name` are read; an unknown field, a value of the wrong kind and a missing `field`, `origin` or `pivot` are refused with the messages of OpenSearch's `ConstructingObjectParser`; a failure inside a field's parser (a point of one or three dimensions, a latitude that is not a number, a `boost` that is not one, a number `origin` outside the long range, which Jackson's `getLongValue` refuses) is `[distance_feature] failed to parse field [<name>]` caused by the inner failure, as `ObjectParser.parseValue` wraps it.
- AC-2: on a `date` field the origin is the field's date in a query, rounded up (`now-1d` at the request's instant; `1500` read as the year 1500, as `strict_date_optional_time` reads it before `epoch_millis`), and the pivot a time value; a pivot that is not one, a pivot of 0, a date the field cannot read and a field neither indexed nor with doc values are refused with OpenSearch's messages.
- AC-3: on a `geo_point` field the origin is a point and the pivot a distance (metres when it has no unit); a number origin, a pivot that is not a distance and a pivot not above 0 are refused with OpenSearch's messages.
- AC-4: on a field of any other mapped type the query is refused with OpenSearch's "Illegal data type" message, on a field type this node does not serve as not supported, and on an unmapped field it matches nothing. The engine's refusals (a pivot not above 0, a latitude out of range) carry the engine's message alone, as Lucene's `IllegalArgumentException` does.
- AC-5: on a geo index of three segments every document with a point is a hit, ranked by distance from the origin, each scored `boost * pivot / (pivot + haversin meters)` within 0.1%; a top-5 search returns the same first five hits and scores as the full search.

## Test plan

AC-1 to AC-5 by `crates/reader/src/dsl/queries/distance_feature_tests.rs`: parse and build over a mapping, and searches of a three-segment shard on the emulator. Red before the query was dispatched: 6 of 6 failed. AC-5 was first seen red with the test index's geo field holding doc values only (no hits), which is why the test index now writes points as the writer does.

## S3 request budget

None added: the points and doc values are read from the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

`date_nanos` fields are not mapped by this node, so the nanosecond form is not served. A point origin on a `date` field is refused with the date parser's message on `GeoPoint.toString()`, as Java's is, so the text matches only to the parser's wording.

Reviews: two independent reviews. One found nothing blocking and noted the saturating read of an out-of-range number `origin`. The other asked for three fixes, all made with tests seen red: engine refusals passed on with the engine's `document query:` prefix, field-parser failures not wrapped as `ObjectParser` wraps them, and the out-of-range `origin` (now read by the shared `long_value`, which refuses past Jackson's bound and accepts 2^63 as Jackson does). Not fixed here, as every query shares them: a negative `boost` is accepted and duplicate keys are not refused.
