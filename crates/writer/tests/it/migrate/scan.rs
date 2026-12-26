//! docs/specs/index-migration (AC-2, AC-3): a migration copies a commit's
//! live root documents with their ids, routing, source and sequence numbers.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::{Expect, Shard, scan_live};
use oss_writer::mapping::{Mapping, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

#[test]
fn the_scan_hands_each_live_root_document_once_with_its_sequence_number() {
    let dir = ByteBuffersDirectory::new();
    {
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        let on = ParseOptions {
            nested: true,
            ..ParseOptions::default()
        };
        let mapping = Mapping::parse_with(
            br#"{"properties":{"t":{"type":"keyword"},"kids":{"type":"nested","properties":{"k":{"type":"keyword"}}}}}"#,
            on,
        )
        .expect("mapping");
        let mut s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
        let e = Expect::default();
        s.index("a", br#"{"t":"x"}"#, false, &e).expect("a");
        s.index_routed(
            "b",
            br#"{"t":"y","kids":[{"k":"1"},{"k":"2"}]}"#,
            Some("r1"),
            false,
            &e,
        )
        .expect("b");
        s.refresh().expect("refresh");
        s.index("c", br#"{"t":"z"}"#, false, &e).expect("c");
        s.index("a", br#"{"t":"x2"}"#, false, &e).expect("a again");
        s.delete("c", &e).expect("c gone");
        s.refresh().expect("refresh");
    }
    let mut seen = Vec::new();
    let n = scan_live(&dir, |doc| {
        seen.push((
            doc.id.to_owned(),
            doc.routing.map(str::to_owned),
            String::from_utf8(doc.source.to_vec()).expect("utf8"),
            doc.seq_no,
        ));
        Ok(())
    })
    .expect("scans");
    seen.sort();
    assert_eq!(n, 2);
    assert_eq!(
        seen,
        [
            ("a".to_owned(), None, r#"{"t":"x2"}"#.to_owned(), 3),
            (
                "b".to_owned(),
                Some("r1".to_owned()),
                r#"{"t":"y","kids":[{"k":"1"},{"k":"2"}]}"#.to_owned(),
                1
            ),
        ],
        "deleted and replaced documents and nested children are left out"
    );
}

#[test]
fn a_refusing_consumer_stops_the_scan() {
    let dir = ByteBuffersDirectory::new();
    {
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        let mapping = Mapping::parse(br#"{"properties":{}}"#).expect("mapping");
        let mut s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
        s.index("a", br#"{}"#, false, &Expect::default())
            .expect("a");
        s.index("b", br#"{}"#, false, &Expect::default())
            .expect("b");
        s.refresh().expect("refresh");
    }
    let mut calls = 0;
    let err = scan_live(&dir, |_| {
        calls += 1;
        Err("stop".to_owned())
    })
    .expect_err("stops");
    assert_eq!(calls, 1);
    assert!(err.contains("stop"));
}
