//! docs/specs/ip-field: `ip` in a mapping and as a Lucene field, as
//! `IpFieldMapper.parseCreateField` adds it at 3.10.0: a 16-byte point and a
//! sorted-set doc value of `InetAddressPoint.encode`, and the stored bytes.

// ARITH: test sizes are small; an overflow panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_codecs::field_infos::DocValuesType;
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::reader::LeafReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document::{self, FieldValue};
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &str = r#"{"properties":{"ip":{"type":"ip"},"lax":{"type":"ip","ignore_malformed":true},"dflt":{"type":"ip","null_value":"::1"},"bare":{"type":"ip","index":false,"doc_values":false,"store":true}}}"#;

fn mapping() -> Mapping {
    Mapping::parse(MAPPING.as_bytes()).expect("mapping")
}

/// The 16 bytes of an IPv4 address mapped into IPv6.
fn v4(a: [u8; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[10] = 0xff;
    out[11] = 0xff;
    out[12..].copy_from_slice(&a);
    out
}

fn ips(source: &str) -> Result<Vec<(String, [u8; 16])>, String> {
    let parsed =
        document::parse(&mapping(), "1", source.as_bytes()).map_err(|e| format!("{e:?}"))?;
    Ok(parsed
        .fields
        .into_iter()
        .filter_map(|(name, v)| match v {
            FieldValue::Ip(b) => Some((name, b)),
            _ => None,
        })
        .collect())
}

fn index(source: &str) -> ByteBuffersDirectory {
    let m = mapping();
    let parsed = document::parse(&m, "1", source.as_bytes()).expect("parses");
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
    dir
}

// AC-1
#[test]
fn an_address_is_its_sixteen_bytes() {
    assert_eq!(
        ips(r#"{"ip":"10.1.2.3"}"#).unwrap(),
        [("ip".to_owned(), v4([10, 1, 2, 3]))]
    );
    let mut six = [0u8; 16];
    six[0] = 0x20;
    six[1] = 0x01;
    six[2] = 0x0d;
    six[3] = 0xb8;
    six[15] = 1;
    assert_eq!(
        ips(r#"{"ip":["2001:db8::1","::ffff:10.1.2.3"]}"#).unwrap(),
        [("ip".to_owned(), six), ("ip".to_owned(), v4([10, 1, 2, 3]))]
    );
    // A null takes the `null_value`; nothing else is added for it.
    let mut one = [0u8; 16];
    one[15] = 1;
    assert_eq!(
        ips(r#"{"dflt":null,"ip":null}"#).unwrap(),
        [("dflt".to_owned(), one)]
    );
}

// AC-2
#[test]
fn text_that_is_not_an_address_fails_or_is_ignored() {
    let err = ips(r#"{"ip":"10.1.2"}"#).unwrap_err();
    assert!(
        err.contains("failed to parse field [ip] of type [ip]")
            && err.contains("'10.1.2' is not an IP string literal."),
        "{err}"
    );
    // A number's text is not an address either.
    assert!(ips(r#"{"ip":167837953}"#).is_err());
    let parsed = document::parse(&mapping(), "1", br#"{"lax":"nope"}"#).expect("ignored");
    assert_eq!(parsed.ignored, ["lax"]);
}

// AC-3
#[test]
fn the_field_holds_a_point_and_a_sorted_set_doc_value() {
    let dir = index(r#"{"ip":["10.1.2.3","2001:db8::1"],"bare":"1.2.3.4"}"#);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let info = segment
        .field_infos()
        .fields
        .iter()
        .find(|f| f.name == "ip")
        .expect("ip")
        .clone();
    assert_eq!(
        (
            info.point_dimension_count,
            info.point_index_dimension_count,
            info.point_num_bytes
        ),
        (1, 1, 16)
    );
    assert_eq!(info.doc_values_type, DocValuesType::SortedSet);
    let mut dv = segment
        .sorted_set_doc_values("ip")
        .expect("reads")
        .expect("doc values");
    assert!(dv.advance_exact(0).expect("advances"));
    let mut values = Vec::new();
    for _ in 0..dv.doc_value_count() {
        let ord = dv.next_ord().expect("ord");
        values.push(dv.lookup_ord(ord).expect("term"));
    }
    // Sorted by their bytes: an IPv6 address under 2001: sorts after
    // the IPv4-mapped prefix of zeroes.
    assert_eq!(values.len(), 2);
    assert_eq!(values[0], v4([10, 1, 2, 3]));
    // A field without points or doc values only stores its bytes.
    let bare = segment
        .field_infos()
        .fields
        .iter()
        .find(|f| f.name == "bare")
        .expect("bare")
        .clone();
    assert_eq!(
        (bare.point_dimension_count, bare.doc_values_type),
        (0, DocValuesType::None)
    );
}

// AC-4
#[test]
fn the_mapping_reads_and_writes_the_ip_parameters() {
    let m = Mapping::parse(br#"{"properties":{"a":{"type":"ip","null_value":"1.1.1.1","ignore_malformed":true,"doc_values":false}}}"#)
        .expect("mapping");
    let json = m.to_json();
    assert!(
        json.contains(
            r#""a":{"type":"ip","doc_values":false,"ignore_malformed":true,"null_value":"1.1.1.1"}"#
        ),
        "{json}"
    );
    let err = Mapping::parse(br#"{"properties":{"a":{"type":"ip","ignore_above":3}}}"#)
        .expect_err("refused");
    assert!(
        err.to_string()
            .contains("unknown parameter [ignore_above] on mapper [a] of type [ip]"),
        "{err}"
    );
}
