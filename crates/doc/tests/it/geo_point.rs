//! docs/specs/geospatial AC-1 and AC-11: `geo_point` in a mapping and as a
//! Lucene field. Expected points come from the encoding's definition
//! (`GeoEncodingUtils`: `floor(degrees / (range / 2^32))`), not from the
//! code under test; no stock-server recordings exist yet.

// ARITH: test sizes are small; an overflow panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::reader::LeafReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document;
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::{Mapping, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const ON: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: None,
    knn_models: false,
    nested: false,
    geo: true,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

const MAPPING: &str = r#"{"properties":{"loc":{"type":"geo_point"},"lax":{"type":"geo_point","ignore_malformed":true}}}"#;

/// `LatLonDocValuesField`'s packed value of a point, from the definition.
fn packed(lat: f64, lon: f64) -> i64 {
    let lat_enc = (lat / (180.0 / 4_294_967_296.0)).floor() as i32;
    let lon_enc = (lon / (360.0 / 4_294_967_296.0)).floor() as i32;
    (i64::from(lat_enc) << 32) | (i64::from(lon_enc) & 0xFFFF_FFFF)
}

fn index(source: &str) -> Result<ByteBuffersDirectory, String> {
    let m = Mapping::parse_with(MAPPING.as_bytes(), ON).expect("mapping");
    let parsed = document::parse(&m, "1", source.as_bytes()).map_err(|e| e.to_string())?;
    let dir = ByteBuffersDirectory::new();
    {
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        let mut indexer = Indexer::new();
        let meta = Meta {
            id: "1",
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source: source.as_bytes(),
        };
        let doc = indexer.document(&mut w, &m, &parsed, &meta).expect("doc");
        w.add_explicit_documents(vec![doc]).expect("add");
        w.commit().expect("commit");
    }
    Ok(dir)
}

fn values(dir: &ByteBuffersDirectory, field: &str) -> Vec<i64> {
    let reader = DirectoryReader::open(dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let Some(mut dv) = segment.sorted_numeric_doc_values(field).expect("reads") else {
        return Vec::new();
    };
    if !dv.advance_exact(0).expect("advances") {
        return Vec::new();
    }
    (0..dv.doc_value_count())
        .map(|_| dv.next_value().expect("a value"))
        .collect()
}

#[test]
fn every_input_form_indexes_to_the_same_encoded_point() {
    let want = packed(41.12, -71.34);
    for form in [
        r#"{"lat":41.12,"lon":-71.34}"#,
        r#"{"lat":"41.12","lon":"-71.34"}"#,
        r#""41.12,-71.34""#,
        r#""41.12, -71.34""#,
        r#"[-71.34,41.12]"#,
        r#"[-71.34,41.12,100]"#,
        r#""POINT (-71.34 41.12)""#,
        r#""point(-71.34 41.12)""#,
        r#"{"type":"Point","coordinates":[-71.34,41.12]}"#,
    ] {
        let dir = index(&format!(r#"{{"loc":{form}}}"#)).unwrap_or_else(|e| panic!("{form}: {e}"));
        assert_eq!(values(&dir, "loc"), [want], "{form}");
    }
}

#[test]
fn a_geohash_indexes_to_its_cell_corner() {
    let dir = index(r#"{"loc":"u4pruydqqvj"}"#).expect("indexes");
    let got = values(&dir, "loc");
    // The cell of an 11-character hash is under a metre wide.
    let near = packed(57.64911, 10.40744);
    assert_eq!(got.len(), 1);
    assert!((got[0] >> 32).abs_diff(near >> 32) < 20_000);
}

#[test]
fn an_array_of_points_keeps_each_point_and_a_point_is_a_two_dimension_point() {
    let dir = index(r#"{"loc":[{"lat":10,"lon":20},"30,40",[50,60]]}"#).expect("indexes");
    let mut want = vec![packed(10.0, 20.0), packed(30.0, 40.0), packed(60.0, 50.0)];
    want.sort_unstable();
    assert_eq!(values(&dir, "loc"), want);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let info = segment.field_infos().field_by_name("loc").expect("field");
    assert_eq!((info.point_dimension_count, info.point_num_bytes), (2, 4));
}

#[test]
fn an_empty_array_and_a_null_add_no_value() {
    assert!(values(&index(r#"{"loc":[]}"#).expect("indexes"), "loc").is_empty());
    assert!(values(&index(r#"{"loc":null}"#).expect("indexes"), "loc").is_empty());
}

#[test]
fn an_invalid_value_is_refused_naming_the_field_unless_ignore_malformed() {
    let e = index(r#"{"loc":{"lat":91,"lon":0}}"#).expect_err("refused");
    assert!(
        e.contains("failed to parse field [loc] of type [geo_point]"),
        "{e}"
    );
    let e = index(r#"{"loc":{"lat":0,"lon":181}}"#).expect_err("refused");
    assert!(
        e.contains("failed to parse field [loc] of type [geo_point]"),
        "{e}"
    );
    for bad in [
        r#""abc,1""#,
        r#"{"lat":1}"#,
        r#"[1]"#,
        r#"[1,2,3,4]"#,
        "true",
        r#""POINT EMPTY""#,
    ] {
        assert!(index(&format!(r#"{{"loc":{bad}}}"#)).is_err(), "{bad}");
    }
    // `ignore_malformed` wraps an out-of-range point and drops what it cannot read.
    let dir = index(r#"{"lax":{"lat":91,"lon":0}}"#).expect("normalized");
    assert_eq!(values(&dir, "lax"), [packed(89.0, 180.0)]);
    let dir = index(r#"{"lax":"nonsense,1"}"#).expect("ignored");
    assert!(values(&dir, "lax").is_empty());
}

#[test]
fn the_field_maps_only_where_the_node_indexes_it_and_round_trips() {
    let off = Mapping::parse(MAPPING.as_bytes()).expect_err("unsupported");
    assert!(off.is_unsupported());
    let m = Mapping::from_descriptor(Some(
        r#"{"properties":{"loc":{"type":"geo_point","doc_values":false,"ignore_z_value":false,"meta":{"a":"b"}}}}"#,
    ))
    .expect("maps");
    assert_eq!(
        m.to_json(),
        r#"{"properties":{"loc":{"type":"geo_point","doc_values":false,"meta":{"a":"b"},"ignore_z_value":false}}}"#
    );
    // `copy_to` is served, and reads back as a list.
    let copied = Mapping::from_descriptor(Some(
        r#"{"properties":{"p":{"type":"geo_point","copy_to":"q"},"q":{"type":"geo_point"}}}"#,
    ))
    .expect("maps");
    assert_eq!(
        copied.to_json(),
        r#"{"properties":{"p":{"type":"geo_point","copy_to":["q"]},"q":{"type":"geo_point"}}}"#
    );
}

/// `null_value` is read in any form a point has, and kept as a lat and lon.
#[test]
fn a_null_value_is_any_form_of_a_point_and_is_written_as_lat_and_lon() {
    for (given, want) in [
        (r#"{"lat":10,"lon":20}"#, r#"{"lat":10.0,"lon":20.0}"#),
        (r#""30,40""#, r#"{"lat":30.0,"lon":40.0}"#),
        ("[50,60]", r#"{"lat":60.0,"lon":50.0}"#),
        ("\"POINT (7 8)\"", r#"{"lat":8.0,"lon":7.0}"#),
    ] {
        let json =
            format!(r#"{{"properties":{{"p":{{"type":"geo_point","null_value":{given}}}}}}}"#);
        let m = Mapping::parse_with(json.as_bytes(), ON).expect(given);
        assert_eq!(
            m.to_json(),
            format!(r#"{{"properties":{{"p":{{"type":"geo_point","null_value":{want}}}}}}}"#),
            "{given}"
        );
        // What it is stored as reads back.
        let again = Mapping::from_descriptor(Some(&m.to_json())).expect("maps");
        assert_eq!(again.to_json(), m.to_json());
    }
}

/// The refusals, with the chain stock reports.
#[test]
fn a_bad_null_value_is_refused_as_stock_refuses_it() {
    let chain = |given: &str| {
        let json =
            format!(r#"{{"properties":{{"p":{{"type":"geo_point","null_value":{given}}}}}}}"#);
        let e = Mapping::parse_with(json.as_bytes(), ON).expect_err(given);
        let mut out = vec![(e.ty, e.reason.clone())];
        let mut at = &e;
        while let Some(c) = &at.caused_by {
            out.push((c.ty, c.reason.clone()));
            at = c;
        }
        out
    };
    let failed = "Failed to parse mapping [_doc]: ";
    assert_eq!(
        chain(r#"{"lat":100,"lon":0}"#),
        [
            (
                "mapper_parsing_exception",
                format!("{failed}illegal latitude value [100.0]")
            ),
            (
                "illegal_argument_exception",
                "illegal latitude value [100.0]".to_owned()
            ),
        ]
    );
    assert_eq!(
        chain(r#"{"lat":0,"lon":200}"#)[1],
        (
            "illegal_argument_exception",
            "illegal longitude value [200.0]".to_owned()
        )
    );
    assert_eq!(
        chain("5")[1],
        ("parse_exception", "geo_point expected".to_owned())
    );
    assert_eq!(
        chain("true")[1],
        ("parse_exception", "geo_point expected".to_owned())
    );
    assert_eq!(
        chain("{}")[1],
        (
            "parse_exception",
            "token [END_OBJECT] not allowed".to_owned()
        )
    );
    assert_eq!(
        chain(r#""abc""#)[1],
        (
            "parse_exception",
            "unsupported symbol [a] in geohash [abc]".to_owned()
        )
    );
}

/// A document's `null` takes the mapping's `null_value`; a missing field and
/// an empty array take nothing.
#[test]
fn a_null_takes_the_null_value_and_nothing_else_does() {
    let m = Mapping::parse_with(
        br#"{"properties":{"p":{"type":"geo_point","null_value":{"lat":10,"lon":20}}}}"#,
        ON,
    )
    .expect("mapping");
    let points = |source: &str| -> Vec<(f64, f64)> {
        document::parse(&m, "1", source.as_bytes())
            .expect("parses")
            .fields
            .into_iter()
            .filter_map(|(_, v)| match v {
                document::FieldValue::GeoPoint { lat, lon } => Some((lat, lon)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(points(r#"{"p":null}"#), [(10.0, 20.0)]);
    assert!(points("{}").is_empty());
    assert!(points(r#"{"p":[]}"#).is_empty());
    assert_eq!(points(r#"{"p":{"lat":1,"lon":2}}"#), [(1.0, 2.0)]);
    // A null among the elements of an array is no point.
    assert!(document::parse(&m, "1", br#"{"p":[null,{"lat":1,"lon":2}]}"#).is_err());
}

#[test]
fn a_geo_point_parameter_is_read_as_the_geometry_mapper_reads_it() {
    let chain = |params: &str| {
        let json = format!(r#"{{"properties":{{"p":{{"type":"geo_point",{params}}}}}}}"#);
        let e = Mapping::parse_with(json.as_bytes(), ON).expect_err(params);
        let mut out = vec![(e.ty, e.reason.clone())];
        let mut at = &e;
        while let Some(c) = &at.caused_by {
            out.push((c.ty, c.reason.clone()));
            at = c;
        }
        out
    };
    let failed = "Failed to parse mapping [_doc]: ";
    // Every parameter left over is named, in order.
    let left =
        "Mapping definition for [p] has unsupported parameters:  [precision : 5] [coerce : true]";
    assert_eq!(
        chain(r#""precision":5,"coerce":true"#),
        [
            ("mapper_parsing_exception", format!("{failed}{left}")),
            ("mapper_parsing_exception", left.to_owned()),
        ]
    );
    let got = chain(r#""ignore_malformed":"maybe""#);
    assert_eq!(
        got[0].1,
        format!("{failed}Could not convert [p.ignore_malformed] to boolean")
    );
    assert_eq!(
        got[2],
        (
            "illegal_argument_exception",
            "Failed to parse value [maybe] as only [true] or [false] are allowed.".to_owned()
        )
    );
    let got = chain(r#""ignore_z_value":null"#);
    assert_eq!(got[1].0, "null_pointer_exception");
    // A string `true` is a flag, and a keyword multi-field maps.
    let ok = r#"{"properties":{"p":{"type":"geo_point","ignore_malformed":"true","fields":{"raw":{"type":"keyword"}}}}}"#;
    let mapping = Mapping::parse_with(ok.as_bytes(), ON).expect("maps");
    assert!(mapping.to_json().contains(r#""ignore_malformed":true"#));
}

#[test]
fn a_value_for_a_geo_point_with_multi_fields_is_refused_as_not_served() {
    let json = r#"{"properties":{"p":{"type":"geo_point","fields":{"raw":{"type":"keyword"}}}}}"#;
    let mapping = Mapping::parse_with(json.as_bytes(), ON).expect("maps");
    let e = document::parse(&mapping, "1", br#"{"p":{"lat":1,"lon":2}}"#)
        .map(|_| ())
        .expect_err("refused");
    assert!(e.is_unsupported(), "{e:?}");
}

#[test]
fn an_update_merges_a_geo_point_as_the_geometry_mapper_does() {
    let parse = |p: &str| {
        let json = format!(r#"{{"properties":{{"p":{{"type":"geo_point"{p}}}}}}}"#);
        Mapping::parse_with(json.as_bytes(), ON).expect("maps")
    };
    // What an update leaves unset stays: each update names one parameter.
    let mut m = parse("");
    for p in [
        r#","ignore_malformed":true"#,
        r#","ignore_z_value":false"#,
        r#","null_value":{"lat":1,"lon":2}"#,
        r#","meta":{"a":"b"}"#,
    ] {
        m = m.merge(&parse(p)).expect("merges");
    }
    assert_eq!(
        m.to_json(),
        r#"{"properties":{"p":{"type":"geo_point","meta":{"a":"b"},"ignore_malformed":true,"ignore_z_value":false,"null_value":{"lat":1.0,"lon":2.0}}}}"#
    );
    // A fixed parameter names itself, and `index` its index options too.
    let e = |p: &str| parse("").merge(&parse(p)).expect_err(p).reason;
    let head = "Mapper for [p] conflicts with existing mapping:\n[";
    assert_eq!(
        e(r#","doc_values":false"#),
        format!("{head}mapper [p] has different [doc_values] values]")
    );
    assert_eq!(
        e(r#","index":false"#),
        format!(
            "{head}mapper [p] has different [index] values, mapper [p] has different [index_options] values]"
        )
    );
    // `index` is never written back.
    assert!(!parse(r#","index":false"#).to_json().contains("index"));
}
