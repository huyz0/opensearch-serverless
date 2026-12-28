//! Tests of the `geo_shape` query's parser and its Lucene query; compiled
//! only under `#[cfg(test)]`.

use lucene_analysis::Analyzer;
use lucene_search::{BooleanQuery, Clause};
use oss_doc::geometry::{Geometry, Point, Rectangle};

use super::geo_shape::{GeoShape, Relation};
use super::*;
use crate::dsl::parse_chunks;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;

fn body(inner: &str) -> String {
    format!(r#"{{"query":{{"geo_shape":{{{inner}}}}}}}"#)
}

fn parsed(inner: &str) -> GeoShape {
    match parse_chunks([body(inner).as_bytes()]).map(|s| s.query) {
        Ok(Some(query)) => match query {
            Query::More(m) => match *m {
                More::GeoShape(g) => *g,
                other => panic!("parsed {other:?}"),
            },
            Query::Named(n) => match n.query {
                Query::More(m) => match *m {
                    More::GeoShape(g) => *g,
                    other => panic!("parsed {other:?}"),
                },
                other => panic!("parsed {other:?}"),
            },
            other => panic!("parsed {other:?}"),
        },
        other => panic!("parsed {other:?}"),
    }
}

/// The refusal's type and reason.
fn refused(inner: &str) -> (&'static str, String) {
    match parse_chunks([body(inner).as_bytes()]) {
        Err(e) => {
            let f = e.into_failure();
            (f.kind, f.reason)
        }
        Ok(s) => panic!("parsed {s:?}"),
    }
}

const POINT: &str = r#"{"type":"point","coordinates":[1,2]}"#;

#[test]
fn a_query_reads_its_field_shape_relation_and_flags() {
    let g = parsed(&format!(
        r#""loc":{{"shape":{POINT},"relation":"WiThIn","strategy":"recursive"}},"boost":2,"_name":"n","ignore_unmapped":true"#
    ));
    assert_eq!(g.field, "loc");
    assert_eq!(g.shape, Geometry::Point(Point::new(1.0, 2.0, f64::NAN)));
    assert_eq!(g.relation, Relation::Within);
    assert_eq!((g.boost, g.ignore_unmapped), (2.0, true));
    let wkt = parsed(r#""loc":{"shape":"BBOX (1, 3, 4, 2)"}"#);
    assert_eq!(
        wkt.shape,
        Geometry::Rectangle(Rectangle::new(1.0, 3.0, 4.0, 2.0).expect("box"))
    );
    assert_eq!(wkt.relation, Relation::Intersects);
}

#[test]
fn nulls_beside_the_field_are_skipped_and_any_value_names_the_query() {
    // XContent's `VALUE_NULL` is no value, so the Java's loop passes over it.
    let g = parsed(&format!(
        r#""loc":{{"shape":{POINT}}},"boost":null,"ignore_unmapped":null,"other":null"#
    ));
    assert_eq!((g.boost, g.ignore_unmapped), (0.0, false));
    let source =
        parse_chunks([body(&format!(r#""loc":{{"shape":{POINT}}},"_name":5"#)).as_bytes()])
            .expect("parses");
    match source.query {
        Some(Query::Named(n)) => assert_eq!(n.name, "5"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_query_without_a_boost_has_a_boost_of_zero() {
    // `ParsedGeometryQueryParams.boost` is a bare float, and `fromXContent`
    // sets it on the builder whether the query names one or not.
    assert_eq!(parsed(&format!(r#""loc":{{"shape":{POINT}}}"#)).boost, 0.0);
    assert_eq!(more(&format!(r#""loc":{{"shape":{POINT}}}"#)).boost(), 0.0);
}

fn more(inner: &str) -> More {
    More::GeoShape(Box::new(parsed(inner)))
}

#[test]
fn parse_refusals_carry_the_javas_messages() {
    let cases = [
        (
            r#""loc":{"relation":"near"}"#.to_owned(),
            ("parsing_exception", "Unknown shape operation [near ]"),
        ),
        (
            r#""loc":{"relation":null}"#.to_owned(),
            (
                "illegal_state_exception",
                "Can't get text on a VALUE_NULL at 1:42",
            ),
        ),
        (
            r#""loc":{"strategy":null}"#.to_owned(),
            (
                "illegal_state_exception",
                "Can't get text on a VALUE_NULL at 1:42",
            ),
        ),
        (
            r#""loc":{"indexed_shape":{"id":null}}"#.to_owned(),
            ("parsing_exception", "unknown token [VALUE_NULL] after [id]"),
        ),
        (
            format!(r#""loc":{{"shape":{POINT}}},"boost":-1"#),
            (
                "illegal_argument_exception",
                "negative [boost] are not allowed in [geo_shape], use a value between 0 and 1 to deboost",
            ),
        ),
        (
            format!(r#""loc":{{"shape":{POINT}}},"boost":-0.0"#),
            (
                "illegal_argument_exception",
                "negative [boost] are not allowed in [geo_shape], use a value between 0 and 1 to deboost",
            ),
        ),
        (
            r#""loc":{"indexed_shape":{"id":"1"},"relation":"within","strategy":"term"}"#
                .to_owned(),
            (
                "illegal_argument_exception",
                "strategy [term] only supports relation [intersects] found relation [within]",
            ),
        ),
        (
            r#""loc":{"strategy":"Term"}"#.to_owned(),
            ("parsing_exception", "Unknown strategy [Term ]"),
        ),
        (
            r#""loc":{"x":1}"#.to_owned(),
            ("parsing_exception", "query does not support [x]"),
        ),
        (
            format!(r#""loc":{{"shape":{POINT}}},"x":1"#),
            ("parsing_exception", "query does not support [x]"),
        ),
        (
            format!(r#""a":{{"shape":{POINT}}},"b":{{}}"#),
            ("parsing_exception", "point specified twice. [b]"),
        ),
        (
            r#""loc":{"indexed_shape":{"id":"1","x":{}}}"#.to_owned(),
            (
                "parsing_exception",
                "unknown token [START_OBJECT] after [x]",
            ),
        ),
        (
            r#""boost":1"#.to_owned(),
            ("illegal_argument_exception", "fieldName is required"),
        ),
        (
            r#""loc":{"relation":"within"}"#.to_owned(),
            (
                "illegal_argument_exception",
                "either shape or indexedShapeId is required",
            ),
        ),
        (
            r#""loc":{"shape":"POINT EMPTY"}"#.to_owned(),
            (
                "illegal_argument_exception",
                "either shape or indexedShapeId is required",
            ),
        ),
        (
            format!(r#""loc":{{"shape":{POINT},"relation":"within","strategy":"term"}}"#),
            (
                "illegal_argument_exception",
                "strategy [term] only supports relation [intersects] found relation [within]",
            ),
        ),
        (
            r#""loc":{"relation":{}}"#.to_owned(),
            (
                "illegal_state_exception",
                "Can't get text on a START_OBJECT at 1:42",
            ),
        ),
        (
            r#""loc":{"shape":7}"#.to_owned(),
            (
                "parse_exception",
                "shape must be an object consisting of type and coordinates",
            ),
        ),
        (
            r#""loc":{"indexed_shape":{"id":"1","index":"shapes"}}"#.to_owned(),
            (
                "illegal_argument_exception",
                "the [geo_shape] query's [indexed_shape] is not supported by this node yet",
            ),
        ),
    ];
    for (inner, (kind, reason)) in cases {
        assert_eq!(refused(&inner), (kind, reason.to_owned()), "{inner}");
    }
}

#[test]
fn a_shape_is_built_only_after_the_whole_query_is_read() {
    // An inverted envelope is refused by `buildGeometry`, in the builder's
    // constructor, after every parse refusal.
    let inverted = r#"{"type":"envelope","coordinates":[[0,0],[1,1]]}"#;
    assert_eq!(
        refused(&format!(r#""loc":{{"shape":{inverted}}},"x":1"#)).1,
        "query does not support [x]"
    );
    let (kind, reason) = refused(&format!(r#""loc":{{"shape":{inverted}}}"#));
    assert_eq!(kind, "illegal_argument_exception");
    assert!(
        reason.contains("max y cannot be less than min x"),
        "{reason}"
    );
    // Without a field, the build refusal still comes first.
    let (_, first) = refused(&format!(r#""":{{"shape":{inverted}}}"#));
    assert!(first.contains("max y cannot be less than min x"), "{first}");
}

#[test]
fn indexed_shape_tolerates_what_the_java_tolerates() {
    // Values other than the four names are skipped; a scalar
    // `indexed_shape` reads on through the field's object.
    assert_eq!(
        refused(r#""loc":{"indexed_shape":{"id":"1","other":2}}"#).1,
        "the [geo_shape] query's [indexed_shape] is not supported by this node yet"
    );
    assert_eq!(
        refused(r#""loc":{"indexed_shape":"x"}"#).1,
        "either shape or indexedShapeId is required"
    );
    // A shape beside an indexed shape wins.
    let g = parsed(&format!(
        r#""loc":{{"indexed_shape":{{"id":"1"}},"shape":{POINT}}}"#
    ));
    assert_eq!(g.shape, Geometry::Point(Point::new(1.0, 2.0, f64::NAN)));
}

#[test]
fn a_shape_nested_too_deep_is_refused() {
    let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
    let (kind, reason) = refused(&format!(
        r#""loc":{{"shape":{{"type":"point","coordinates":{deep}}}}}"#
    ));
    assert_eq!(kind, "illegal_argument_exception");
    assert_eq!(
        reason,
        "a geo_shape nested more than 100 levels deep is not supported by this node yet"
    );
}

const MAPPING: &str = r#"{"properties":{"s":{"type":"geo_shape"},"p":{"type":"geo_point"},
    "k":{"type":"keyword"},"v":{"type":"knn_vector","dimension":2}}}"#;

fn built(inner: &str) -> Result<BooleanQuery, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let source = parse_chunks([body(inner).as_bytes()]).expect("parses");
    to_lucene(source.query.as_ref().expect("a query"), &cx)
}

fn build_refusal(inner: &str) -> (&'static str, String) {
    let f = built(inner).expect_err("refused");
    (f.kind, f.reason)
}

/// The single clause of a built query, under its boost.
fn clause(inner: &str) -> Clause {
    let q = built(inner).expect("builds");
    assert_eq!(q.must.len(), 1, "{q:?}");
    q.must.into_iter().next().expect("one")
}

#[test]
fn field_refusals_carry_the_javas_messages() {
    let cases = [
        (
            format!(r#""nope":{{"shape":{POINT}}}"#),
            "failed to find type for field [nope]",
        ),
        (
            format!(r#""_id":{{"shape":{POINT}}}"#),
            "Field [_id] is of unsupported type [_id] for [geo_shape] query",
        ),
        (
            format!(r#""k":{{"shape":{POINT}}}"#),
            "Field [k] is of unsupported type [keyword] for [geo_shape] query",
        ),
        (
            format!(r#""v":{{"shape":{POINT}}}"#),
            "Field [v] is of unsupported type [knn_vector] for [geo_shape] query",
        ),
        (
            format!(r#""p":{{"shape":{POINT},"relation":"within"}}"#),
            "WITHIN query relation not supported for Field [p].",
        ),
        (
            format!(r#""p":{{"shape":{POINT}}}"#),
            "Field [p] does not support point queries",
        ),
        (
            r#""p":{"shape":"MULTIPOINT (1 2, 3 4)"}"#.to_owned(),
            "Field [p] does not support multipoint queries",
        ),
        (
            r#""p":{"shape":"LINESTRING (1 2, 3 4)"}"#.to_owned(),
            "Field [p] does not support linestring queries",
        ),
        (
            r#""p":{"shape":"MULTILINESTRING ((1 2, 3 4))"}"#.to_owned(),
            "Field [p] does not support multilinestring queries",
        ),
        (
            r#""p":{"shape":"GEOMETRYCOLLECTION (BBOX (0, 1, 1, 0), POINT (1 2))"}"#.to_owned(),
            "Field [p] does not support point queries",
        ),
    ];
    for (inner, reason) in cases {
        assert_eq!(
            build_refusal(&inner),
            ("query_shard_exception", reason.to_owned()),
            "{inner}"
        );
    }
}

#[test]
fn an_unmapped_field_under_ignore_unmapped_matches_nothing() {
    let c = clause(&format!(
        r#""nope":{{"shape":{POINT}}},"ignore_unmapped":true"#
    ));
    assert!(matches!(c, Clause::MatchNoDocs(_)), "{c:?}");
}

#[test]
fn a_shape_query_is_constant_scored_under_its_boost() {
    // No boost is a boost of zero.
    let c = clause(r#""s":{"shape":"BBOX (0, 1, 1, 0)"}"#);
    let Clause::Boost(b) = c else { panic!("{c:?}") };
    assert_eq!(b.boost, 0.0);
    assert!(matches!(&*b.inner, Clause::ConstantScore(_)), "{b:?}");
    let one = clause(r#""s":{"shape":"BBOX (0, 1, 1, 0)"},"boost":1"#);
    assert!(matches!(one, Clause::ConstantScore(_)), "{one:?}");
    // Every relation builds over a shape field.
    for relation in ["intersects", "disjoint", "within", "contains"] {
        let c = clause(&format!(
            r#""s":{{"shape":"POLYGON ((0 0, 1 0, 1 1, 0 0))","relation":"{relation}"}},"boost":1"#
        ));
        assert!(matches!(c, Clause::ConstantScore(_)), "{relation}: {c:?}");
    }
}

#[test]
fn a_shape_with_no_lucene_geometry_matches_nothing() {
    let empty = clause(r#""s":{"shape":"MULTIPOINT EMPTY"},"boost":1"#);
    assert!(matches!(empty, Clause::MatchNoDocs(_)), "{empty:?}");
    let collection =
        clause(r#""s":{"shape":{"type":"geometrycollection","geometries":[]}},"boost":1"#);
    assert!(
        matches!(collection, Clause::MatchNoDocs(_)),
        "{collection:?}"
    );
}

#[test]
fn shape_and_lucene_refusals_pass_through_with_their_types() {
    // Lucene refuses a point beyond range.
    assert_eq!(
        build_refusal(r#""s":{"shape":"POINT (0 100)"}"#),
        (
            "illegal_argument_exception",
            "invalid latitude 100.0; must be between -90.0 and 90.0".to_owned()
        )
    );
    // The decomposer refuses a hole outside its shell.
    let (kind, reason) =
        build_refusal(r#""s":{"shape":"POLYGON ((0 0, 1 0, 1 1, 0 0), (5 5, 6 5, 6 6, 5 5))"}"#);
    assert_eq!(kind, "invalid_shape_exception", "{reason}");
}

/// The single clause a whole query (not a `geo_shape` one) builds to.
fn query_clause(query: &str) -> Result<Clause, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let source = parse_chunks([format!(r#"{{"query":{query}}}"#).as_bytes()]).expect("parses");
    let q = to_lucene(source.query.as_ref().expect("a query"), &cx)?;
    Ok(q.must.into_iter().next().expect("one"))
}

#[test]
fn bounding_box_and_distance_queries_build_shape_queries_on_a_shape_field() {
    let bbox = query_clause(
        r#"{"geo_bounding_box":{"s":{"top_left":{"lat":1,"lon":0},"bottom_right":{"lat":0,"lon":1}}}}"#,
    )
    .expect("builds");
    assert!(
        format!("{bbox:?}").contains("geo_bounding_box_shape(s,"),
        "{bbox:?}"
    );
    let distance = query_clause(r#"{"geo_distance":{"distance":"10km","s":{"lat":0,"lon":0}}}"#)
        .expect("builds");
    assert!(
        format!("{distance:?}").contains("geo_distance_shape(s,"),
        "{distance:?}"
    );
    // Lucene's circle refuses what ignore_malformed lets through.
    let malformed = query_clause(
        r#"{"geo_distance":{"distance":"10km","validation_method":"ignore_malformed","s":{"lat":100,"lon":0}}}"#,
    )
    .expect_err("refused");
    assert_eq!(
        (malformed.kind, malformed.reason.as_str()),
        (
            "illegal_argument_exception",
            "invalid latitude 100.0; must be between -90.0 and 90.0"
        )
    );
    // Strict validation comes first, as on a point field.
    let strict = query_clause(r#"{"geo_distance":{"distance":"10km","s":{"lat":100,"lon":0}}}"#)
        .expect_err("refused");
    assert_eq!(
        (strict.kind, strict.reason.as_str()),
        (
            "query_shard_exception",
            "couldn't validate latitude/ longitude values"
        )
    );
    let unmapped = query_clause(
        r#"{"geo_distance":{"distance":"10km","ignore_unmapped":true,"nope":{"lat":0,"lon":0}}}"#,
    )
    .expect("ignored");
    assert!(matches!(unmapped, Clause::MatchNoDocs(_)), "{unmapped:?}");
    // Coerce wraps the centre first.
    query_clause(
        r#"{"geo_distance":{"distance":"10km","validation_method":"coerce","s":{"lat":100,"lon":0}}}"#,
    )
    .expect("coerced");
    // A keyword field is still refused with the processors' message.
    let refused = query_clause(r#"{"geo_distance":{"distance":"10km","k":{"lat":0,"lon":0}}}"#)
        .expect_err("refused");
    assert!(
        refused
            .reason
            .contains("Must be one of [geo_point] or [geo_shape]"),
        "{}",
        refused.reason
    );
}
