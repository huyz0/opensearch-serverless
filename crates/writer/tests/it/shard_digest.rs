//! docs/specs/search-shard-pruning AC-2: the pruning digest of a shard's commit.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_format::{DigestBound, DigestType};
use oss_writer::index::Digested;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &[u8] = br#"{"properties":{
    "n":{"type":"long"},"i":{"type":"integer"},"b":{"type":"byte"},
    "d":{"type":"double"},"f":{"type":"float"},"h":{"type":"half_float"},
    "t":{"type":"date"},"c":{"type":"date","format":"epoch_millis"},
    "k":{"type":"keyword"},"x":{"type":"long","index":false}}}"#;

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(MAPPING).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}

fn index(s: &mut Shard<'_>, id: &str, body: &str) {
    s.index(id, body.as_bytes(), false, &Expect::default())
        .unwrap();
}

#[test]
fn a_shard_with_no_commit_has_no_digest() {
    let dir = ByteBuffersDirectory::new();
    let s = shard(&dir);
    assert_eq!(s.pruning_digest(), None);
}

#[test]
fn the_digest_spans_every_segment_of_the_commit() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    index(
        &mut s,
        "1",
        r#"{"n":5,"i":-7,"b":3,"d":-0.0,"f":2.5,"h":1.5,"t":"2024-01-02T00:00:00Z","c":5,"k":"a","x":9}"#,
    );
    s.refresh().unwrap();
    index(
        &mut s,
        "2",
        r#"{"n":-9007199254740993,"i":40,"d":1e300,"f":-1.25,"t":1000,"c":6}"#,
    );
    index(&mut s, "3", r#"{"n":[1,9007199254740993]}"#);
    s.refresh().unwrap();
    let digest = s.pruning_digest().expect("a digest");
    let field = |name: &str| digest.field(name).unwrap_or_else(|| panic!("{name}"));
    let n = field("n");
    assert_eq!(n.ty, DigestType::Long);
    assert_eq!(
        (n.min, n.max),
        (
            DigestBound::Int(-9_007_199_254_740_993),
            DigestBound::Int(9_007_199_254_740_993)
        )
    );
    let i = field("i");
    assert_eq!(
        (i.ty, i.min, i.max),
        (
            DigestType::Integer,
            DigestBound::Int(-7),
            DigestBound::Int(40)
        )
    );
    assert_eq!(field("b").ty, DigestType::Byte);
    let d = field("d");
    assert_eq!(d.min.as_f64().map(f64::to_bits), Some((-0.0f64).to_bits()));
    assert_eq!(d.max.as_f64(), Some(1e300));
    let f = field("f");
    assert_eq!((f.min.as_f64(), f.max.as_f64()), (Some(-1.25), Some(2.5)));
    let t = field("t");
    assert_eq!(t.ty, DigestType::Date);
    assert_eq!(
        (t.min, t.max),
        // `1000` is the year 1000 under strict_date_optional_time, tried first.
        (
            DigestBound::Int(-30_610_224_000_000),
            DigestBound::Int(1_704_153_600_000)
        )
    );
    assert_eq!(
        t.format.as_deref(),
        Some("strict_date_optional_time||epoch_millis")
    );
    assert_eq!(t.locale.as_deref(), Some("und"));
    assert_eq!(field("c").format.as_deref(), Some("epoch_millis"));
    for absent in ["h", "k", "x"] {
        assert!(digest.field(absent).is_none(), "{absent} is not digested");
    }
}

#[test]
fn after_deletes_and_a_merge_the_digest_still_covers_every_live_value() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    for round in 0..12i64 {
        index(
            &mut s,
            &round.to_string(),
            &format!(r#"{{"n":{}}}"#, round * 10),
        );
        s.refresh().unwrap();
    }
    s.delete("0", &Expect::default()).unwrap();
    s.refresh().unwrap();
    let digest = s.pruning_digest().expect("a digest");
    let n = digest.field("n").unwrap();
    let (DigestBound::Int(min), DigestBound::Int(max)) = (n.min, n.max) else {
        panic!("integral bounds");
    };
    assert!(min <= 10 && max >= 110, "{min}..{max}");
}
