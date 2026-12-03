//! docs/specs/query-percolate AC-1 and AC-2: the `percolator` field in a
//! mapping and in a document, as `PercolatorFieldMapper` (modules/percolator)
//! maps and indexes it. A query whose terms are not extracted is indexed as
//! one term, `failed`, of `<field>.extraction_result` (`processQuery`), docs
//! only and without doc values, and adds nothing to `_field_names`.

use std::sync::Mutex;

use lucene_codecs::field_infos::{DocValuesType, IndexOptions};
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document::{self, FieldValue, PercolatorAnalyzer, PercolatorPolicy};
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::{Mapping, MappingError, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &str = r#"{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"}}}"#;

fn mapping(json: &str) -> Result<Mapping, MappingError> {
    let options = ParseOptions {
        percolator: true,
        ..ParseOptions::default()
    };
    Mapping::parse_with(json.as_bytes(), options)
}

fn root_cause(e: &MappingError) -> &MappingError {
    e.caused_by.as_deref().map_or(e, root_cause)
}

/// Refuses a query naming `bad`, and records every query it is shown.
#[derive(Default)]
struct Recording {
    seen: Mutex<Vec<(String, String)>>,
}

impl PercolatorAnalyzer for Recording {
    fn analyze(&self, mapping: &Mapping, field: &str, query: &str) -> Result<(), MappingError> {
        assert!(mapping.to_json().contains("percolator"));
        self.seen
            .lock()
            .expect("lock")
            .push((field.to_owned(), query.to_owned()));
        if query.contains("bad") {
            return Err(MappingError::of_kind(
                "parsing_exception",
                "unknown query [bad]",
            ));
        }
        Ok(())
    }
}

#[test]
fn a_mapping_holds_percolator_fields_with_meta_alone() {
    let m = mapping(MAPPING).expect("mapping");
    let written = r#"{"properties":{"k":{"type":"keyword"},"query":{"type":"percolator"}}}"#;
    assert_eq!(m.to_json(), written);
    let meta = r#"{"properties":{"q":{"type":"percolator","meta":{"a":"b"}}}}"#;
    assert_eq!(mapping(meta).expect("meta").to_json(), meta);
    // A node that cannot check the queries refuses the mapping (ADR 0112).
    let e = Mapping::parse(MAPPING.as_bytes()).unwrap_err();
    assert!(e.is_unsupported(), "{e:?}");
    assert!(
        e.reason
            .contains("field type [percolator] on field [query]"),
        "{e:?}"
    );
    assert_eq!(
        Mapping::from_descriptor(Some(MAPPING))
            .expect("stored")
            .to_json(),
        m.to_json()
    );
    // The queries are verified from `_source`, which cannot be turned off.
    let no_source = r#"{"_source":{"enabled":false},"properties":{"q":{"type":"percolator"}}}"#;
    assert!(mapping(no_source).unwrap_err().is_unsupported());
    let refused = |json: &str| root_cause(&mapping(json).unwrap_err()).reason.clone();
    assert_eq!(
        refused(r#"{"properties":{"q":{"type":"percolator","foo":true}}}"#),
        "unknown parameter [foo] on mapper [q] of type [percolator]"
    );
}

#[test]
fn a_checked_query_is_shown_to_the_analyzer_and_indexed_as_failed() {
    let m = mapping(MAPPING).expect("mapping");
    let analyzer = Recording::default();
    let source = r#"{"query":{"term":{"k":{"value":"x","boost":1.50}}},"k":"y"}"#;
    let parsed = document::parse_checked(
        &m,
        "1",
        None,
        source.as_bytes(),
        PercolatorPolicy::Checked(&analyzer),
    )
    .expect("parsed");
    assert_eq!(
        parsed.fields,
        vec![
            (
                "query.extraction_result".to_owned(),
                FieldValue::Extraction("failed")
            ),
            ("k".to_owned(), FieldValue::Keyword("y".to_owned())),
        ]
    );
    assert_eq!(
        *analyzer.seen.lock().expect("lock"),
        vec![(
            "query".to_owned(),
            r#"{"term":{"k":{"value":"x","boost":1.50}}}"#.to_owned()
        )]
    );
}

#[test]
fn refusals_carry_java_s_messages() {
    let m = mapping(MAPPING).expect("mapping");
    let analyzer = Recording::default();
    let checked = |source: &str| {
        document::parse_checked(
            &m,
            "1",
            None,
            source.as_bytes(),
            PercolatorPolicy::Checked(&analyzer),
        )
        .unwrap_err()
    };
    let e = checked(r#"{"query":{"bad":{}}}"#);
    assert_eq!(
        (e.ty, e.reason.as_str()),
        ("mapper_parsing_exception", "failed to parse")
    );
    assert_eq!(
        (root_cause(&e).ty, root_cause(&e).reason.as_str()),
        ("parsing_exception", "unknown query [bad]")
    );
    let e = checked(r#"{"query":[{"match_all":{}},{"match_all":{}}]}"#);
    assert_eq!(e.reason, "failed to parse");
    assert_eq!(
        (root_cause(&e).ty, root_cause(&e).reason.as_str()),
        (
            "illegal_argument_exception",
            "a document can only contain one percolator query"
        )
    );
    for value in ["null", r#""match_all""#, "1"] {
        let e = checked(&format!(r#"{{"query":{value}}}"#));
        assert_eq!(
            (root_cause(&e).ty, root_cause(&e).reason.as_str()),
            (
                "parsing_exception",
                "[_na] query malformed, must start with start_object"
            ),
            "{value}"
        );
    }
    // A writer without the analyzer refuses rather than index unchecked.
    let e = document::parse_routed(&m, "1", None, br#"{"query":{"match_all":{}}}"#).unwrap_err();
    assert!(
        root_cause(&e)
            .reason
            .contains("without the reader's query parser"),
        "{e:?}"
    );
    // The reader's overlay reads a document the writer accepted.
    let trusted = document::parse(&m, "1", br#"{"query":{"bad":{}}}"#).expect("trusted");
    assert_eq!(
        trusted.fields,
        vec![(
            "query.extraction_result".to_owned(),
            FieldValue::Extraction("failed")
        )]
    );
}

#[test]
fn the_extraction_term_is_docs_only_without_doc_values() {
    let m = mapping(MAPPING).expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut indexer = Indexer::new();
    let analyzer = Recording::default();
    for (id, source) in [
        ("1", r#"{"query":{"match_all":{}}}"#),
        ("2", r#"{"query":{"term":{"k":"x"}}}"#),
        ("3", r#"{"k":"no query"}"#),
    ] {
        let parsed = document::parse_checked(
            &m,
            id,
            None,
            source.as_bytes(),
            PercolatorPolicy::Checked(&analyzer),
        )
        .expect("parsed");
        let meta = Meta {
            id,
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source: source.as_bytes(),
        };
        let doc = indexer
            .document_routed(&mut w, &m, &parsed, &meta, None)
            .expect("doc");
        w.add_explicit_documents(vec![doc]).expect("add");
    }
    w.commit().expect("commit");
    drop(w);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let infos = &segment.field_infos().fields;
    let info = infos
        .iter()
        .find(|f| f.name == "query.extraction_result")
        .expect("extraction field");
    assert_eq!(info.index_options, IndexOptions::Docs);
    assert!(info.omit_norms);
    assert_eq!(info.doc_values_type, DocValuesType::None);
    assert!(
        !infos.iter().any(|f| f.name == "query"),
        "no field of its own"
    );
    let df = |field: &str, term: &str| segment.doc_freq(field, term.as_bytes()).expect("df");
    assert_eq!(df("query.extraction_result", "failed"), 2);
    assert_eq!(df("_field_names", "query"), 0);
}
