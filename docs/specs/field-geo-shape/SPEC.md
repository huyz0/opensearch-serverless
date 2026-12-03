# Field type: geo_shape

## Serves

The "Geospatial" row of [java-dependencies](../../java-dependencies.md) and [geospatial](../geospatial/SPEC.md), which lists `geo_shape` as not served; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory). Owner rule (2026-11-28): native, no Java in the runtime path.

## Change

`geo_shape` arrives in four slices, each its own PR:

1. **Geometry and parsers (this slice).** `oss-doc::geometry` holds OpenSearch's geometry model (`libs/geo`: `Point`, `Line`, `LinearRing`, `Polygon`, `MultiPoint`, `MultiLine`, `MultiPolygon`, `GeometryCollection`, `Rectangle`, `Circle`, with their constructors' checks and messages) and `geometry::parse`, which reads a field value as `GeometryParser.parse` does: an object as GeoJSON (`GeoJson.fromXContent`, its `ConstructingObjectParser` and `CoordinateNode`), a string as WKT (`WellKnownText.fromWKT`, with `StreamTokenizer` emulated), `null` as no value, then `StandardValidator` for `ignore_z_value`. Options: `orientation` (the mapping's default ring order), `coerce` (close an open ring) and `ignore_z_value`. Nothing calls it yet; the mapping type is still refused as unsupported.
   `geometry::prepare` then makes a parsed geometry ready for Lucene as `GeoShapeIndexer.prepareForIndexing` does: points normalized, lines cut at the antimeridian (`GeoLineDecomposer`), polygons cut and their holes reassigned (`GeoPolygonDecomposer`, its edge graph kept in arenas so Java's identity comparisons are index comparisons), collections flattened, a circle refused.
2. Mapping and indexing: the `geo_shape` parameters and write-back, `GeoShapeIndexer.indexShape` (triangles through `LatLonShape`, a box across the dateline as two), doc values.
3. The `geo_shape` query.
4. `geo_bounding_box` and `geo_distance` over a shape field.

## Acceptance criteria

- AC-1: a GeoJSON value of each shape type (`Point`, `MultiPoint`, `LineString`, `MultiLineString`, `Polygon`, `MultiPolygon`, `GeometryCollection`, `Envelope`/`bbox`, `Circle`) reads as the Java reads it, with `orientation` (per document or the default), `coerce` and `ignore_z_value`; every refusal the Java gives (a malformed `coordinates` array, a shape of the wrong depth, a parameter the type does not take, a value of the wrong kind, a member of a collection) carries the Java's exception type, message and cause chain.
- AC-2: a WKT value reads as `WellKnownText.fromWKT` reads it, geometry for geometry and message for message, on every row of `crates/doc/tests/fixtures/geometry/wkt.tsv`, a fixture written by the Java itself (`WktFixtures.java` over `libs/geo` at 3.10.0). Numbers read as `Double.parseDouble` reads them, hexadecimal ones (`0x1.8p3`) included, bit for bit on every row of `crates/doc/tests/fixtures/numbers/hex-doubles.tsv` (written by `HexDoubles.java`); this widens `oss_doc::mapping::java_parse_double` for every caller, each of which ports a `Double.parseDouble`.
- AC-3: the geometry constructors refuse unmatched coordinate arrays, a line of fewer than two points, a ring that does not close, a polygon of fewer than four points or with holes of other dimensions, an inverted rectangle, a negative radius and a collection that is empty or mixes dimensions, with `libs/geo`'s messages; a geometry has altitudes when its first member does.

- AC-4: `geometry::prepare` gives the geometry, or the exception type and message, that `GeoShapeIndexer.prepareForIndexing` gives, with either orientation, on every row of `crates/doc/tests/fixtures/geometry/prepare.tsv`, written by the Java itself (`PrepareFixtures.java`, with the decomposers compiled from the OpenSearch 3.10.0 source against the small stubs in `fixtures/geometry/stubs/`): points beyond range, lines crossing the antimeridian once or many times, polygons crossing it in either direction and orientation, holes on either side or across it, pinched, self-intersecting and dateline-touching rings, and 790 random polygons and lines (918 rows).

## Differs

- Java prefixes an `XContentParseException` message with the token's location (`[1:23] `); these messages leave it out, as the rest of this node's parse errors do.
- A GeoJSON `coordinates` array whose reading would end inside one of its own objects, so that the tokens Java leaves to `ObjectParser` include a field name or an object's end, is refused as unsupported rather than followed; no such array has been found that does not fail earlier.
- A polygon whose edge graph never closes would loop forever in Java; here every walk of the graph is counted, and past a bound quadratic in the polygon's edges, or once the ring walks (each step of which may add a point) take more than sixteen steps an edge, it fails with `invalid_shape_exception` ("the polygon's edges do not close"). No input has been found that reaches it; unit tests in `polygon_split/graph.rs` see both bounds fail.
- Java cuts a line into one piece a turn of its span, so a longitude of 1e14 runs out of heap, and where a cut rounds to the point it was cut from (longitudes from about 1e15) it loops forever. Here a line cut into more than two pieces a point plus 4,096, or whose cut makes no progress, is refused with `invalid_shape_exception` ("line crosses the dateline too many times"). Lines up to about 1.4 million degrees of span are cut as the Java cuts them.
- The `NullPointerException` messages for an envelope corner that is not a point are the helpful-NPE text javac's debug names would give (`"uL"`, `"lR"`); they are not checked against a running Java.

## Test plan

AC-1 by `crates/doc/tests/geometry_geojson.rs` and `geometry_geojson_refusals.rs`, its expectations read off `GeoJson.java`, `ObjectParser.java` and `ConstructingObjectParser.java` (the Java needs the server's classpath to run). AC-2 by `crates/doc/tests/geometry_wkt.rs` over the generated fixture; a planted wrong line in the fixture turns it red. AC-3 by `crates/doc/tests/geometry_model.rs` and the fixture's refusal rows. The hexadecimal numbers of AC-2 by `crates/doc/tests/java_double_hex.rs`. AC-4 by `crates/doc/tests/geometry_prepare.rs` over the generated fixture; a planted wrong line turns it red. The line bound by `lines_wrapping_without_bound_are_refused` in the same file.
