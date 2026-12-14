//! Tests of the `distance_feature` query; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_geo};

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"distance_feature":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn df(body: &str) -> (DistanceFeature, f32) {
    match parsed(body) {
        Ok(More::DistanceFeature(q, boost)) => (*q, boost),
        other => panic!("{other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("parsed {m:?}"),
    }
}

#[test]
fn each_form_of_origin_and_the_standard_fields_are_read() {
    let (q, boost) = df(r#"{"field":"at","origin":"now-1d","pivot":"7d","boost":2}"#);
    assert_eq!(
        q,
        DistanceFeature {
            field: "at".into(),
            origin: Origin::Text("now-1d".into()),
            pivot: "7d".into(),
        }
    );
    assert_eq!(boost, 2.0);
    assert_eq!(
        df(r#"{"field":"at","origin":1500,"pivot":"1s"}"#).0.origin,
        Origin::Long(1500)
    );
    // `longValue()` drops a fraction.
    assert_eq!(
        df(r#"{"field":"at","origin":2.9,"pivot":"1s"}"#).0.origin,
        Origin::Long(2)
    );
    assert_eq!(
        df(r#"{"field":"g","origin":[4.0,52.0],"pivot":"1km"}"#)
            .0
            .origin,
        Origin::Point(52.0, 4.0)
    );
    assert_eq!(
        df(r#"{"pivot":"1km","origin":{"lat":1.5,"lon":-2},"field":"g"}"#)
            .0
            .origin,
        Origin::Point(1.5, -2.0)
    );
    let named = parse_chunks([
        br#"{"query":{"distance_feature":{"field":"g","origin":"1,2","pivot":"1m","_name":"x"}}}"#
            .as_slice(),
    ])
    .map(|s| s.query);
    assert!(
        matches!(&named, Ok(Some(Query::Named(n))) if n.name == "x"),
        "{named:?}"
    );
}

#[test]
fn what_the_constructing_parser_refuses_is_refused_with_its_message() {
    let f = refused(r#"{"field":"at","origin":1,"pivot":"1s","pivt":1}"#);
    assert_eq!(f.kind, "x_content_parse_exception");
    assert!(
        f.reason
            .contains("[distance_feature] unknown field [pivt] did you mean [pivot]?"),
        "{f:?}"
    );
    for (body, name, kind) in [
        (r#"{"field":1}"#, "field", "VALUE_NUMBER"),
        (r#"{"field":"at","pivot":7}"#, "pivot", "VALUE_NUMBER"),
        (r#"{"field":"at","origin":true}"#, "origin", "VALUE_BOOLEAN"),
        (r#"{"field":"at","origin":null}"#, "origin", "VALUE_NULL"),
        (r#"{"field":"at","boost":[]}"#, "boost", "START_ARRAY"),
    ] {
        let f = refused(body);
        assert!(
            f.reason.contains(&format!(
                "[distance_feature] {name} doesn't support values of type: {kind}"
            )),
            "{body}: {f:?}"
        );
    }
    // Jackson's `getLongValue` refuses a number outside the long range.
    for n in ["9223372036854775808", "-9223372036854775809", "1e30"] {
        let f = refused(&format!(r#"{{"field":"at","origin":{n},"pivot":"1s"}}"#));
        assert_eq!(f.kind, "x_content_parse_exception");
        assert!(
            f.reason
                .ends_with("[distance_feature] failed to parse field [origin]"),
            "{n}: {f:?}"
        );
        let c = f.cause.as_deref().expect("a cause");
        assert_eq!(c.kind, "input_coercion_exception");
        assert!(
            c.reason
                .contains(&format!("Numeric value ({n}) out of range of `long`")),
            "{n}: {c:?}"
        );
    }
    // Jackson's bound is `> Long.MAX_VALUE` as a double, so 2^63 itself is read.
    assert_eq!(
        df(r#"{"field":"at","origin":9.223372036854775808e18,"pivot":"1s"}"#)
            .0
            .origin,
        Origin::Long(i64::MAX)
    );
    assert_eq!(
        df(r#"{"field":"at","origin":9223372036854775807,"pivot":"1s"}"#)
            .0
            .origin,
        Origin::Long(i64::MAX)
    );
    assert_eq!(
        df(r#"{"field":"at","origin":-9.2e18,"pivot":"1s"}"#)
            .0
            .origin,
        Origin::Long(-9_200_000_000_000_000_000)
    );
    let f = refused(r#"{"origin":1}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(f.reason.contains("Required [field, pivot]"), "{f:?}");
    // A field parser's failure is wrapped, as `ObjectParser.parseValue` wraps it.
    for (body, name, cause) in [
        (
            r#"{"field":"g","origin":[1],"pivot":"1m"}"#,
            "origin",
            "at least two dimensions",
        ),
        (
            r#"{"field":"g","origin":[1,2,3],"pivot":"1m"}"#,
            "origin",
            "ignore_z_value",
        ),
        (
            r#"{"field":"g","origin":{"lat":"x","lon":1},"pivot":"1m"}"#,
            "origin",
            "must be valid double values",
        ),
        (
            r#"{"field":"at","origin":1,"pivot":"1s","boost":"abc"}"#,
            "boost",
            "abc",
        ),
    ] {
        let f = refused(body);
        assert_eq!(f.kind, "x_content_parse_exception", "{body}");
        assert!(
            f.reason.ends_with(&format!(
                "[distance_feature] failed to parse field [{name}]"
            )),
            "{body}: {f:?}"
        );
        let c = f
            .cause
            .as_deref()
            .unwrap_or_else(|| panic!("{body}: no cause"));
        assert!(c.reason.contains(cause), "{body}: {c:?}");
    }
}

const MAPPING: &str = r#"{"properties":{"at":{"type":"date"},"g":{"type":"geo_point"},
    "tag":{"type":"keyword"},"year":{"type":"integer"},"fmt":{"type":"date","format":"basic_ordinal_date"},
    "hidden":{"type":"date","index":false,"doc_values":false}}}"#;

const NOW: i64 = 1_700_000_000_000;

fn built(body: &str) -> Result<Clause, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: Some(NOW),
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let (q, _) = df(body);
    build(&cx, &q)
}

fn key(body: &str) -> String {
    match built(body) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::Document(d) => d.key,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn build_failure(body: &str) -> Failure {
    match built(body) {
        Err(f) => f,
        Ok(q) => panic!("built {q:?}"),
    }
}

#[test]
fn a_date_origin_is_read_as_the_field_reads_a_date_and_the_pivot_as_a_time() {
    assert_eq!(
        key(r#"{"field":"at","origin":1700000000000,"pivot":"2s"}"#),
        "distance_feature(at,1700000000000,2000)"
    );
    // A number is read as its text, so four digits are a year, which the
    // field's `strict_date_optional_time` reads before `epoch_millis`; the
    // round-up parser defaults it to 1500-01-01T23:59:59.999.
    assert_eq!(
        key(r#"{"field":"at","origin":1500,"pivot":"2s"}"#),
        "distance_feature(at,-14831683200001,2000)"
    );
    assert_eq!(
        key(r#"{"field":"at","origin":"now-1d","pivot":"1h"}"#),
        format!("distance_feature(at,{},3600000)", NOW - 86_400_000)
    );
    // Rounded up, as `parseToLong(origin, true, ..)` reads it.
    assert_eq!(
        key(r#"{"field":"at","origin":"2020-01-01","pivot":"1d"}"#),
        "distance_feature(at,1577923199999,86400000)"
    );
    let f = build_failure(r#"{"field":"at","origin":1,"pivot":"7"}"#);
    assert!(
        f.reason
            .contains("failed to parse setting [distance_feature.pivot] with value [7]"),
        "{f:?}"
    );
    let f = build_failure(r#"{"field":"at","origin":1,"pivot":"0s"}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "pivotDistance must be > 0, got 0"
        )
    );
    let f = build_failure(r#"{"field":"at","origin":"tomorrow","pivot":"1s"}"#);
    assert!(f.reason.contains("tomorrow"), "{f:?}");
    let f = build_failure(r#"{"field":"at","origin":[1,2],"pivot":"1s"}"#);
    assert!(f.reason.contains("2.0, 1.0"), "{f:?}");
    let f = build_failure(r#"{"field":"hidden","origin":1,"pivot":"1s"}"#);
    assert!(
        f.reason.contains(
            "Cannot search on field [hidden] since it is both not indexed, and does not have doc_values enabled."
        ),
        "{f:?}"
    );
}

#[test]
fn a_geo_origin_and_pivot_are_read_as_the_geo_point_field_reads_them() {
    assert_eq!(
        key(r#"{"field":"g","origin":"1.5,2","pivot":"2km"}"#),
        "distance_feature(g,1.5,2.0,2000.0)"
    );
    assert_eq!(
        key(r#"{"field":"g","origin":{"lat":1,"lon":2},"pivot":"10"}"#),
        "distance_feature(g,1.0,2.0,10.0)"
    );
    let f = build_failure(r#"{"field":"g","origin":5,"pivot":"1m"}"#);
    assert!(
        f.reason
            .contains("Illegal type [class java.lang.Long] for [origin]!"),
        "{f:?}"
    );
    let f = build_failure(r#"{"field":"g","origin":"1,2","pivot":"far"}"#);
    assert_eq!(f.kind, "number_format_exception");
    let f = build_failure(r#"{"field":"g","origin":"1,2","pivot":"-1m"}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(
        f.reason.starts_with("pivotDistance must be > 0, got -1.0"),
        "{f:?}"
    );
    let f = build_failure(r#"{"field":"g","origin":{"lat":100,"lon":0},"pivot":"1km"}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(f.reason.starts_with("invalid latitude 100.0"), "{f:?}");
    let f = build_failure(r#"{"field":"g","origin":"not a hash!","pivot":"1km"}"#);
    assert!(!f.reason.is_empty(), "{f:?}");
}

#[test]
fn other_fields_are_refused_and_an_unmapped_one_matches_nothing() {
    for (field, ty) in [("tag", "keyword"), ("year", "integer")] {
        let f = build_failure(&format!(r#"{{"field":"{field}","origin":1,"pivot":"1s"}}"#));
        assert!(
            f.reason.contains(&format!(
                "Illegal data type of [{ty}]![distance_feature] query can only be run on a date, date_nanos or geo_point field type!"
            )),
            "{f:?}"
        );
    }
    let f = build_failure(r#"{"field":"fmt","origin":1,"pivot":"1s"}"#);
    assert!(f.reason.contains("[distance_feature] on"), "{f:?}");
    let none = built(r#"{"field":"nope","origin":1,"pivot":"1s"}"#);
    assert!(matches!(none, Ok(Clause::MatchNoDocs(_))), "{none:?}");
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("dfeat", DOCS).segments_of(15).with_geo();
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = StdArc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(StdArc::new(store), cache, "", &spec.name, 0).expect("opens")
}

fn hits(shard: &OpenShard<Emulator>, query: &str, size: usize) -> Hits {
    let body = format!(r#"{{"size":{size},"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

#[test]
fn a_search_ranks_every_geo_document_by_its_distance_from_the_origin() {
    let shard = shard();
    // Document `i` lies `i` half degrees east of the origin, so nearer is
    // lower; 100 km is a little under two documents' spacing.
    let q = r#"{"distance_feature":{"field":"g","origin":[0,0],"pivot":"100km","boost":3}}"#;
    let all = hits(&shard, q, 100);
    assert_eq!(all.total, DOCS as u64);
    let docs: Vec<i32> = all.hits.iter().map(|h| h.doc).collect();
    let want: Vec<i32> = (0..DOCS as i32).collect();
    assert_eq!(docs, want);
    for (h, i) in all.hits.iter().zip(0..DOCS) {
        let (lat, lon) = doc_geo(i);
        assert_eq!(lat, 0.0);
        // One degree of the equator is 111.19 km in `haversinMeters`.
        let meters = lon * 111_194.9;
        let want = 3.0 * 100_000.0 / (100_000.0 + meters);
        let got = f64::from(h.score.expect("scored"));
        assert!((got - want).abs() < 1e-3 * want, "doc {i}: {got} vs {want}");
    }
    // A top-n search keeps the same top hits as the full one.
    let top = hits(&shard, q, 5);
    assert_eq!(
        top.hits
            .iter()
            .map(|h| (h.doc, h.score))
            .collect::<Vec<_>>(),
        all.hits[..5]
            .iter()
            .map(|h| (h.doc, h.score))
            .collect::<Vec<_>>()
    );
}
