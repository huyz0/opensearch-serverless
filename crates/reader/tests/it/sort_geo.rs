//! The `_geo_distance` sort over a `geo_point` field: its order, its validation and what
//! it refuses. Document `i` is `i` half degrees east of `(0, 0)` on the equator.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, ShardError, SortValue, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: usize = 12;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("geosort", DOCS).with_geo();
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(store, cache, "", &spec.name, 0).expect("opens")
}

/// The failure's reason, for a body that does not parse or a search that is refused.
fn run(shard: &OpenShard<Emulator>, sort: &str) -> Result<Hits, String> {
    let body = format!(r#"{{"size":{DOCS},"query":{{"match_all":{{}}}},"sort":[{sort}]}}"#);
    let source = parse_chunks([body.as_bytes()]).map_err(|e| e.into_failure().reason)?;
    search(shard, "idx", &source, &Analyzer::standard(None))
        .map_err(|e: ShardError| format!("{:?}", e.failure))
}

fn geo(point: &str, extra: &str) -> String {
    format!(r#"{{"_geo_distance":{{"g":{point}{extra}}}}}"#)
}

fn distances(h: &Hits) -> Vec<f64> {
    h.hits
        .iter()
        .map(|hit| match &hit.sort[0] {
            SortValue::Double(d) => *d,
            other => panic!("not a distance: {other:?}"),
        })
        .collect()
}

#[test]
fn documents_are_ordered_by_their_distance_from_the_origin() {
    let shard = shard();
    let origin = r#"{"lat":0,"lon":0}"#;
    let asc = run(&shard, &geo(origin, r#","order":"asc""#)).expect("asc");
    let docs: Vec<i32> = asc.hits.iter().map(|h| h.doc).collect();
    assert_eq!(docs, (0..DOCS as i32).collect::<Vec<_>>());
    let d = distances(&asc);
    assert_eq!(d[0], 0.0);
    assert!(d.windows(2).all(|w| w[0] < w[1]), "{d:?}");
    // half a degree of longitude on the equator is about 55.6 km
    assert!((d[1] - 55_597.0).abs() < 100.0, "{d:?}");
    let desc = run(&shard, &geo(origin, r#","order":"desc""#)).expect("desc");
    let docs: Vec<i32> = desc.hits.iter().map(|h| h.doc).collect();
    assert_eq!(docs, (0..DOCS as i32).rev().collect::<Vec<_>>());
    // the origin may be an array of points, a string or a geohash-free pair
    for point in [
        r#"[{"lat":0,"lon":0}]"#,
        r#""0,0""#,
        r#"[0,0]"#,
        r#"[{"lat":0,"lon":0},{"lat":0,"lon":3}]"#,
    ] {
        run(&shard, &geo(point, "")).unwrap_or_else(|e| panic!("{point}: {e}"));
    }
}

#[test]
fn an_origin_is_validated_as_the_method_says() {
    let shard = shard();
    let edge = run(&shard, &geo(r#"{"lat":90,"lon":-180}"#, "")).expect("on the edge");
    assert_eq!(edge.hits.len(), DOCS);
    for (point, want) in [
        (r#"{"lat":91,"lon":0}"#, "illegal latitude value [91.0]"),
        (r#"{"lat":-91,"lon":0}"#, "illegal latitude value [-91.0]"),
        (r#"{"lat":0,"lon":181}"#, "illegal longitude value [181.0]"),
        (
            r#"{"lat":0,"lon":-181}"#,
            "illegal longitude value [-181.0]",
        ),
    ] {
        let said = run(&shard, &geo(point, "")).expect_err("refused");
        assert!(said.contains(want), "{point}: {said}");
        assert!(said.contains("[GeoDistanceSort] for field [g]"), "{said}");
    }
    // IGNORE_MALFORMED skips the parse check, and Lucene refuses the point; COERCE wraps it
    let outside = r#"{"lat":91,"lon":0}"#;
    let said = run(
        &shard,
        &geo(outside, r#","validation_method":"IGNORE_MALFORMED""#),
    )
    .expect_err("refused by Lucene");
    assert!(
        said.contains("invalid latitude 91.0; must be between -90.0 and 90.0"),
        "{said}"
    );
    let far = r#"{"lat":0,"lon":181}"#;
    let said = run(
        &shard,
        &geo(far, r#","validation_method":"IGNORE_MALFORMED""#),
    )
    .expect_err("refused by Lucene");
    assert!(
        said.contains("invalid longitude 181.0; must be between -180.0 and 180.0"),
        "{said}"
    );
    let coerced = run(&shard, &geo(outside, r#","validation_method":"COERCE""#)).expect("coerced");
    let wrapped = run(&shard, &geo(r#"{"lat":89,"lon":180}"#, "")).expect("wrapped by hand");
    // A point beyond the pole is the same place as its wrapped one.
    assert_eq!(distances(&coerced), distances(&wrapped));
}

#[test]
fn a_field_that_is_not_a_geo_point_or_not_mapped_is_refused_unless_ignored() {
    let shard = shard();
    let said = run(&shard, r#"{"_geo_distance":{"tag":{"lat":0,"lon":0}}}"#).expect_err("refused");
    assert!(
        said.contains("SortedSetOrdinalsIndexFieldData cannot be cast"),
        "{said}"
    );
    let said = run(&shard, r#"{"_geo_distance":{"n":{"lat":0,"lon":0}}}"#).expect_err("refused");
    assert!(
        said.contains("SortedNumericIndexFieldData cannot be cast"),
        "{said}"
    );
    let missing = r#"{"_geo_distance":{"nope":{"lat":0,"lon":0}"#;
    let said = run(&shard, &format!("{missing}}}}}")).expect_err("refused");
    assert!(
        said.contains("failed to find mapper for [nope] for geo distance based sort"),
        "{said}"
    );
    let got = run(&shard, &format!(r#"{missing},"ignore_unmapped":true}}}}"#)).expect("ignored");
    assert_eq!(got.hits.len(), DOCS);
}

#[test]
fn the_body_is_parsed_as_stock_parses_it() {
    let shard = shard();
    let p = r#"{"lat":0,"lon":0}"#;
    // one field twice is one field; two fields are refused
    run(
        &shard,
        &format!(r#"{{"_geo_distance":{{"g":[{p}],"g":{p}}}}}"#),
    )
    .expect("one field");
    let said = run(
        &shard,
        &format!(r#"{{"_geo_distance":{{"g":{p},"h":{p}}}}}"#),
    )
    .expect_err("two");
    assert!(
        said.contains("Trying to reset fieldName to [h], already set to [g]"),
        "{said}"
    );
    // a number for a field that already has a point, and for a key that is not a field
    let said = run(&shard, &format!(r#"{{"_geo_distance":{{"g":{p},"g":5}}}}"#)).expect_err("n");
    assert!(
        said.contains("Only geohashes of type string supported for field [g]"),
        "{said}"
    );
    let said = run(
        &shard,
        &format!(r#"{{"_geo_distance":{{"g":{p},"zzz":5}}}}"#),
    )
    .expect_err("z");
    assert!(
        said.contains("[_geo_distance] does not support [zzz]"),
        "{said}"
    );
}
