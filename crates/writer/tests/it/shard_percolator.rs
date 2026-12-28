//! docs/specs/query-percolate AC-2 and docs/specs/query-percolate-extract
//! AC-5: a shard's policy for a percolator value. A live write is checked by
//! the node's analyzer, or refused without one; a replay of the shard's own
//! log never fails, whatever the replaying node holds: it indexes what the
//! analyzer extracts, or `failed` when there is no analyzer or it refuses.

use oss_writer::index::ReplayWal;
use std::sync::Arc;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use oss_format::WalRecord;
use oss_writer::document::{Extracted, PercolatorAnalyzer};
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
    fn analyze(&self, _: &Mapping, _: &str, _: &str) -> Result<Extracted, MappingError> {
        Err(MappingError::of_kind(
            "parsing_exception",
            "refused by the check",
        ))
    }
}

/// Extracts one term from every query.
struct OneTerm;

impl PercolatorAnalyzer for OneTerm {
    fn analyze(&self, _: &Mapping, _: &str, _: &str) -> Result<Extracted, MappingError> {
        Ok(Extracted::Narrowed {
            terms: vec![("k".to_owned(), b"x".to_vec())],
            verified: true,
            match_all: false,
            msm: 1,
        })
    }
}

/// The documents of the committed segments holding `term` in `field`.
fn doc_freq(dir: &ByteBuffersDirectory, field: &str, term: &[u8]) -> i32 {
    DirectoryReader::open(dir)
        .expect("open")
        .segment_readers()
        .iter()
        .map(|s| s.doc_freq(field, term).expect("df"))
        .sum()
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
    bare.refresh().expect("refresh");
    assert_eq!(doc_freq(&dir, "query.extraction_result", b"failed"), 1);
    let dir = ByteBuffersDirectory::new();
    let mut checked = shard(&dir).with_percolator(Arc::new(RefuseAll));
    assert!(checked.replay(&record).expect("replays unchecked"));
    checked.refresh().expect("refresh");
    assert_eq!(checked.live_docs(), Some(1));
    assert_eq!(doc_freq(&dir, "query.extraction_result", b"failed"), 1);
    // A node with an analyzer indexes what a live write indexes.
    let dir = ByteBuffersDirectory::new();
    let mut narrowing = shard(&dir).with_percolator(Arc::new(OneTerm));
    assert!(narrowing.replay(&record).expect("replays"));
    narrowing.refresh().expect("refresh");
    assert_eq!(doc_freq(&dir, "query.extraction_result", b"failed"), 0);
    assert_eq!(doc_freq(&dir, "query.extraction_result", b"complete"), 1);
    assert_eq!(doc_freq(&dir, "query.extracted_terms", b"k\0x"), 1);
}
