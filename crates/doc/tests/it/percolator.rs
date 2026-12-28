//! docs/specs/query-percolate AC-1 and AC-2 and docs/specs/query-percolate-extract
//! AC-5: the `percolator` field in a mapping and in a document, as
//! `PercolatorFieldMapper` (modules/percolator) maps and indexes it
//! (`processQuery`). A query whose terms are not extracted is one term,
//! `failed`, of `<field>.extraction_result`, docs only and without doc values,
//! and adds nothing to `_field_names`. One the analyzer narrows adds its terms,
//! its result, its minimum as a NUMERIC doc value, and `_field_names`.

use std::sync::Mutex;

use lucene_codecs::field_infos::{DocValuesType, IndexOptions};
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document::{self, Extracted, FieldValue, PercolatorAnalyzer, PercolatorPolicy};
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
    fn analyze(
        &self,
        mapping: &Mapping,
        field: &str,
        query: &str,
    ) -> Result<Extracted, MappingError> {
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
        Ok(extracted(query))
    }
}

/// What the node's `QueryAnalyzer` gives each test query, by its kind.
fn extracted(query: &str) -> Extracted {
    let narrowed =
        |terms: &[(&str, &str)], verified: bool, match_all: bool, msm: i64| Extracted::Narrowed {
            terms: terms
                .iter()
                .map(|(f, v)| ((*f).to_owned(), v.as_bytes().to_vec()))
                .collect(),
            verified,
            match_all,
            msm,
        };
    if query.contains("match_all") {
        narrowed(&[], true, true, 0)
    } else if query.contains("match_none") {
        narrowed(&[], true, false, 0)
    } else if query.contains("bool") {
        narrowed(&[("k", "x"), ("k", "y")], true, false, 2)
    } else if query.contains("match_phrase") {
        narrowed(&[("t", "a"), ("t", "b")], false, false, 2)
    } else if query.contains("term") {
        narrowed(&[("k", "x")], true, false, 1)
    } else {
        Extracted::Unknown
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
fn a_checked_query_is_shown_to_the_analyzer_and_indexed_with_its_extraction() {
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
    let field = |n: &str, v: FieldValue| (n.to_owned(), v);
    assert_eq!(
        parsed.fields,
        vec![
            field(
                "query.extracted_terms",
                FieldValue::ExtractedTerm(b"k\0x".to_vec())
            ),
            field(
                "query.extraction_result",
                FieldValue::Extraction("complete")
            ),
            field("query", FieldValue::FieldName),
            field(
                "query.minimum_should_match_field",
                FieldValue::ExtractionMinimum(1)
            ),
            field("k", FieldValue::Keyword("y".to_owned())),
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
    // The reader's overlay reads a document the writer accepted, and a
    // replay whose analysis fails indexes it as `failed`, as does one of a
    // query the overlay could narrow.
    let failed = vec![(
        "query.extraction_result".to_owned(),
        FieldValue::Extraction("failed"),
    )];
    for source in [r#"{"query":{"bad":{}}}"#, r#"{"query":{"term":{"k":"x"}}}"#] {
        let trusted = document::parse(&m, "1", source.as_bytes()).expect("trusted");
        assert_eq!(trusted.fields, failed, "{source}");
    }
    let replayed = |source: &str| {
        document::parse_checked(
            &m,
            "1",
            None,
            source.as_bytes(),
            PercolatorPolicy::Replayed(&analyzer),
        )
        .expect("replayed")
        .fields
    };
    assert_eq!(replayed(r#"{"query":{"bad":{}}}"#), failed);
    // A replay with an analyzer indexes what a checked write indexes.
    let term = r#"{"query":{"term":{"k":"x"}}}"#;
    let written = document::parse_checked(
        &m,
        "1",
        None,
        term.as_bytes(),
        PercolatorPolicy::Checked(&analyzer),
    )
    .expect("checked");
    assert_eq!(replayed(term), written.fields);
}

#[test]
fn each_extraction_is_indexed_as_java_indexes_it() {
    let m = mapping(MAPPING).expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut indexer = Indexer::new();
    let analyzer = Recording::default();
    let sources = [
        r#"{"query":{"match_all":{}}}"#,
        r#"{"query":{"term":{"k":"x"}}}"#,
        r#"{"k":"no query"}"#,
        r#"{"query":{"bool":{"must":[{"term":{"k":"x"}},{"term":{"k":"y"}}]}}}"#,
        r#"{"query":{"match_phrase":{"t":"a b"}}}"#,
        r#"{"query":{"match_none":{}}}"#,
        r#"{"query":{"range":{"n":{"gte":1}}}}"#,
    ];
    for (id, source) in (0_u8..).zip(sources) {
        let id = id.to_string();
        let parsed = document::parse_checked(
            &m,
            &id,
            None,
            source.as_bytes(),
            PercolatorPolicy::Checked(&analyzer),
        )
        .expect("parsed");
        let meta = Meta {
            id: &id,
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
    let info = |name: &str| {
        infos
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    for terms in ["query.extraction_result", "query.extracted_terms"] {
        assert_eq!(info(terms).index_options, IndexOptions::Docs, "{terms}");
        assert!(info(terms).omit_norms, "{terms}");
        assert_eq!(info(terms).doc_values_type, DocValuesType::None, "{terms}");
    }
    let msm = info("query.minimum_should_match_field");
    assert_eq!(msm.doc_values_type, DocValuesType::Numeric);
    assert_eq!(msm.index_options, IndexOptions::None);
    assert!(
        !infos.iter().any(|f| f.name == "query"),
        "no field of its own"
    );
    let df = |field: &str, term: &[u8]| segment.doc_freq(field, term).expect("df");
    // match_all and the range; match_all, the term, the bool and match_none;
    // the phrase.
    assert_eq!(df("query.extraction_result", b"failed"), 2);
    assert_eq!(df("query.extraction_result", b"complete"), 4);
    assert_eq!(df("query.extraction_result", b"partial"), 1);
    assert_eq!(df("query.extracted_terms", b"k\0x"), 2);
    assert_eq!(df("query.extracted_terms", b"k\0y"), 1);
    assert_eq!(df("query.extracted_terms", b"t\0b"), 1);
    // Every query whose result is not unknown.
    assert_eq!(df("_field_names", b"query"), 5);
    let (meta, data) = segment.doc_values_for_field(msm.number).expect("values");
    let entry = meta.numeric_entry(msm.number).expect("numeric");
    let value =
        |doc: i32| lucene_codecs::doc_values::numeric_value(data, entry, doc).expect("value");
    assert_eq!(
        [0, 1, 3, 4, 5].map(value),
        [Some(0), Some(1), Some(2), Some(2), Some(0)]
    );
    assert_eq!([2, 6].map(value), [None, None]);
}
