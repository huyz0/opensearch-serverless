//! docs/specs/query-percolate AC-2: a shard's policy for a percolator value.
//! A live write is checked by the node's analyzer, or refused without one; a
//! replay of the shard's own log indexes the value unchecked, so a write
//! accepted live never fails on replay, whatever the replaying node holds.

use std::sync::Arc;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_format::WalRecord;
use oss_writer::document::PercolatorAnalyzer;
use oss_writer::index::{Expect, Refused, Shard};
use oss_writer::mapping::{Mapping, MappingError};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &str = r#"{"properties":{"query":{"type":"percolator"}}}"#;

const DOC: &str = r#"{"query":{"match_all":{}}}"#;

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::from_descriptor(Some(MAPPING)).expect("mapping");
    Shard::new(dir, w, mapping, 1, Box::new(|| 0)).expect("shard")
}

/// Refuses every query.
struct RefuseAll;

impl PercolatorAnalyzer for RefuseAll {
    fn analyze(&self, _: &Mapping, _: &str, _: &str) -> Result<(), MappingError> {
        Err(MappingError::of_kind(
            "parsing_exception",
            "refused by the check",
        ))
    }
}

fn refusal(r: Result<impl Sized, Refused>) -> String {
    match r {
        Err(Refused::Mapping(e)) => format!("{e:?}"),
        Err(other) => panic!("not a mapping refusal: {other:?}"),
        Ok(_) => panic!("accepted"),
    }
}

#[test]
fn a_live_write_is_checked_or_refused_without_an_analyzer() {
    let dir = ByteBuffersDirectory::new();
    let mut bare = shard(&dir);
    let why = refusal(bare.index("1", DOC.as_bytes(), false, &Expect::default()));
    assert!(why.contains("without the reader's query parser"), "{why}");
    let dir = ByteBuffersDirectory::new();
    let mut checked = shard(&dir).with_percolator(Arc::new(RefuseAll));
    let why = refusal(checked.index("1", DOC.as_bytes(), false, &Expect::default()));
    assert!(why.contains("refused by the check"), "{why}");
}

#[test]
fn a_replay_indexes_the_logged_value_unchecked_on_any_node() {
    let record = WalRecord::index("1".to_owned(), DOC.to_owned(), 0, 1, 1);
    let dir = ByteBuffersDirectory::new();
    let mut bare = shard(&dir);
    assert!(bare.replay(&record).expect("replays without an analyzer"));
    let dir = ByteBuffersDirectory::new();
    let mut checked = shard(&dir).with_percolator(Arc::new(RefuseAll));
    assert!(checked.replay(&record).expect("replays unchecked"));
    checked.refresh().expect("refresh");
    assert_eq!(checked.live_docs(), Some(1));
}
