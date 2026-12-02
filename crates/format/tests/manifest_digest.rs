//! The commit manifest's pruning digest: the Java's bytes, a round trip,
//! and what is dropped rather than misread.

use oss_format::{
    CommitManifest, DigestBound, DigestField, DigestType, FileLocation, ManifestEntry,
    PruningDigest, Register, encode_manifest, encode_manifest_with_digest,
};

// A recorded fixture is a few kilobytes, read whole like the other fixture tests.
#[allow(clippy::disallowed_methods)]
fn fixture(path: &str) -> Vec<u8> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/");
    std::fs::read(format!("{root}{path}")).unwrap()
}

fn java_digest(path: &str) -> PruningDigest {
    let bytes = fixture(path);
    let register = Register::parse(&bytes).unwrap();
    CommitManifest::parse(register.value)
        .unwrap()
        .digest
        .unwrap()
}

fn manifest_with(digest: &str) -> Vec<u8> {
    format!(r#"{{"term":1,"files":{{}},"digest":{digest}}}"#).into_bytes()
}

fn parsed(digest: &str) -> PruningDigest {
    let bytes = manifest_with(digest);
    CommitManifest::parse(&bytes).unwrap().digest.unwrap()
}

#[test]
fn a_java_date_and_integer_digest_is_read() {
    let digest = java_digest("compat-blobs/segments/compat-range#compat-range-uuid#0/manifest");
    let published = digest.field("published").unwrap();
    assert_eq!(published.ty, DigestType::Date);
    assert_eq!(published.min, DigestBound::Int(946_598_400_000));
    assert_eq!(published.max, DigestBound::Int(1_262_304_000_000));
    assert_eq!(
        published.format.as_deref(),
        Some("strict_date_optional_time||epoch_millis")
    );
    assert_eq!(published.locale.as_deref(), Some("und"));
    let year = digest.field("year").unwrap();
    assert_eq!(year.ty, DigestType::Integer);
    assert_eq!(
        (year.min, year.max),
        (DigestBound::Int(1999), DigestBound::Int(2010))
    );
    assert_eq!(year.format, None);
    assert_eq!(digest.fields().len(), 2);
}

#[test]
fn a_java_long_digest_is_read() {
    let digest = java_digest("shell-blobs/segments/fixture#fixture-uuid-0000000#0/manifest");
    let n = digest.field("n").unwrap();
    assert_eq!(
        (n.ty, n.min, n.max),
        (DigestType::Long, DigestBound::Int(0), DigestBound::Int(2))
    );
}

#[test]
fn a_manifest_without_a_digest_has_none() {
    let manifest = CommitManifest::parse(br#"{"term":1,"files":{}}"#).unwrap();
    assert_eq!(manifest.digest, None);
}

#[test]
fn a_written_digest_reads_back_and_sits_where_the_java_puts_it() {
    let digest = PruningDigest::new(vec![
        DigestField {
            name: "ts".into(),
            ty: DigestType::Date,
            min: DigestBound::Int(-5),
            max: DigestBound::Int(1_700_000_000_000),
            format: Some("strict_date_optional_time||epoch_millis".into()),
            locale: Some("und".into()),
        },
        DigestField {
            name: "price".into(),
            ty: DigestType::Double,
            min: DigestBound::float(-0.5).unwrap(),
            max: DigestBound::float(1e300).unwrap(),
            format: None,
            locale: None,
        },
        DigestField {
            name: "whole".into(),
            ty: DigestType::Float,
            min: DigestBound::float(2.0).unwrap(),
            max: DigestBound::float(3.0).unwrap(),
            format: None,
            locale: None,
        },
    ]);
    let location = FileLocation::Whole { term_dir: "t=3" }.encode();
    let files = [ManifestEntry {
        name: "_0.si",
        location,
        length: 10,
    }];
    let bytes = encode_manifest_with_digest(3, Some("n1"), &files, 4, -1, Some(&digest)).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let at_digest = text.find("\"digest\"").unwrap();
    assert!(text.find("\"lengths\"").unwrap() < at_digest);
    assert!(at_digest < text.find("\"wal_ordinal\"").unwrap());
    assert!(
        text.contains(r#""whole":{"type":"float","min":2.0,"max":3.0}"#),
        "{text}"
    );
    let back = CommitManifest::parse(&bytes).unwrap();
    assert_eq!(back.digest.as_ref(), Some(&digest));
    assert_eq!(back.term, 3);
}

#[test]
fn an_empty_or_absent_digest_is_not_written() {
    let none = encode_manifest(1, None, &[], -1, -1).unwrap();
    let empty =
        encode_manifest_with_digest(1, None, &[], -1, -1, Some(&PruningDigest::default())).unwrap();
    assert_eq!(none, empty);
    assert!(!String::from_utf8(none).unwrap().contains("digest"));
}

#[test]
fn unknown_keys_types_and_incomplete_fields_are_dropped() {
    let digest = parsed(
        r#"{"a":{"type":"long","min":1,"max":2,"extra":{"x":[1,2]}},
            "half":{"type":"half_float","min":1,"max":2},
            "nomin":{"type":"long","max":2},
            "notype":{"min":1,"max":2},
            "odd":5,
            "list":[1],
            "fraction":{"type":"long","min":1.5,"max":2},
            "big":{"type":"integer","min":0,"max":3000000000},
            "backwards":{"type":"long","min":3,"max":2},
            "d":{"type":"double","min":1,"max":2.5e3}}"#,
    );
    let names: Vec<&str> = digest.fields().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["a", "d"]);
    let d = digest.field("d").unwrap();
    assert_eq!(d.min.as_f64(), Some(1.0));
    assert_eq!(d.max.as_f64(), Some(2500.0));
}

#[test]
fn a_digest_that_is_no_object_is_refused() {
    assert!(CommitManifest::parse(&manifest_with("5")).is_err());
    assert!(
        CommitManifest::parse(br#"{"term":1,"files":{},"digest":{"a":{"type":"long""#).is_err()
    );
}

#[test]
fn the_union_keeps_only_fields_both_digest_alike_over_both_ranges() {
    let one = parsed(
        r#"{"a":{"type":"long","min":5,"max":9},"b":{"type":"long","min":1,"max":1},
            "c":{"type":"double","min":1.5,"max":2.0},
            "t":{"type":"date","min":1,"max":2,"format":"x","locale":"und"}}"#,
    );
    let two = parsed(
        r#"{"a":{"type":"long","min":1,"max":7},"c":{"type":"double","min":-1.0,"max":0.5},
            "t":{"type":"date","min":1,"max":2,"format":"y","locale":"und"}}"#,
    );
    let union = one.union(&two);
    let names: Vec<&str> = union.fields().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["a", "c"]);
    let a = union.field("a").unwrap();
    assert_eq!((a.min, a.max), (DigestBound::Int(1), DigestBound::Int(9)));
    let c = union.field("c").unwrap();
    assert_eq!((c.min.as_f64(), c.max.as_f64()), (Some(-1.0), Some(2.0)));
}

#[test]
fn a_repeated_field_keeps_the_first() {
    let digest =
        parsed(r#"{"a":{"type":"long","min":1,"max":2},"a":{"type":"long","min":0,"max":9}}"#);
    let a = digest.field("a").unwrap();
    assert_eq!((a.min, a.max), (DigestBound::Int(1), DigestBound::Int(2)));
}
