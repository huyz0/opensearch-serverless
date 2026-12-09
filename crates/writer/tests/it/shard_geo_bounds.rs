//! docs/specs/prune-geo-bounds AC-2: the box of a shard's `geo_point` fields.

use lucene_index::document::LatLonPoint;
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_format::GeoRange;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &[u8] = br#"{"properties":{
    "loc":{"type":"geo_point"},"unused":{"type":"geo_point"}}}"#;

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse_with(MAPPING, ParseOptions::STORED).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}

fn index(s: &mut Shard<'_>, id: &str, body: &str) {
    s.index(id, body.as_bytes(), false, &Expect::default())
        .unwrap();
}

/// A point's encoded latitude and longitude.
fn encoded(lat: f64, lon: f64) -> (i32, i32) {
    let packed = LatLonPoint::encode(lat, lon).unwrap();
    let int = |b: &[u8]| i32::from_be_bytes(b.try_into().unwrap()) ^ i32::MIN;
    (int(&packed[..4]), int(&packed[4..]))
}

#[test]
fn the_box_spans_every_segment_and_a_delete_inside_a_segment_never_narrows_it() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    index(&mut s, "1", r#"{"loc":{"lat":10.0,"lon":20.0}}"#);
    s.refresh().unwrap();
    index(&mut s, "2", r#"{"loc":{"lat":-30.5,"lon":170.25}}"#);
    index(&mut s, "3", r#"{"loc":[{"lat":40.0,"lon":-179.0}]}"#);
    s.refresh().unwrap();
    let digest = s.pruning_digest().expect("a digest");
    let geo = digest.bounds().geo_bound("loc").expect("loc box");
    let (lat_lo, lon_lo) = encoded(-30.5, -179.0);
    let (lat_hi, lon_hi) = encoded(40.0, 170.25);
    assert_eq!(
        geo.range,
        GeoRange {
            lat: (lat_lo, lat_hi),
            lon: (lon_lo, lon_hi)
        }
    );
    for none in ["unused"] {
        assert!(digest.bounds().geo_bound(none).is_none(), "{none}");
    }
    s.delete("2", &Expect::default()).unwrap();
    s.refresh().unwrap();
    let after = s.pruning_digest().expect("a digest");
    let kept = after.bounds().geo_bound("loc").expect("loc box").range;
    assert!(
        kept.lat.0 <= lat_lo
            && kept.lat.1 >= lat_hi
            && kept.lon.0 <= lon_lo
            && kept.lon.1 >= lon_hi,
        "a delete narrowed the box: {kept:?}"
    );
}
