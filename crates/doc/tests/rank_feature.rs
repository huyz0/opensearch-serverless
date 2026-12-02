//! docs/specs/field-rank-feature AC-1 and AC-2: `rank_feature` in a mapping
//! and as Lucene's `FeatureField("_feature", name, value)`. Expected
//! frequencies come from the encoding's definition (`floatToIntBits(value)
//! >>> 15`), not from the code under test.

use lucene_codecs::field_infos::IndexOptions;
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::reader::IndexReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document::{self, FieldValue};
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::{Mapping, MappingError};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &str = r#"{"properties":{"k":{"type":"keyword"},"o":{"properties":{"neg":{"type":"rank_feature","positive_score_impact":false}}},"pr":{"type":"rank_feature"}}}"#;

fn mapping(json: &str) -> Result<Mapping, MappingError> {
    Mapping::parse(json.as_bytes())
}

fn parse(source: &str) -> Result<Vec<(String, FieldValue)>, MappingError> {
    let m = mapping(MAPPING).expect("mapping");
    document::parse(&m, "1", source.as_bytes()).map(|d| d.fields)
}

fn index(sources: &[&str]) -> ByteBuffersDirectory {
    let m = mapping(MAPPING).expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut indexer = Indexer::new();
    for (i, source) in sources.iter().enumerate() {
        let id = i.to_string();
        let parsed = document::parse(&m, &id, source.as_bytes()).expect("parsed");
        let meta = Meta {
            id: &id,
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source: source.as_bytes(),
        };
        let doc = indexer.document(&mut w, &m, &parsed, &meta).expect("doc");
        w.add_explicit_documents(vec![doc]).expect("add");
    }
    w.commit().expect("commit");
    drop(w);
    dir
}

/// `FeatureField`'s frequency of `value`.
fn freq(value: f32) -> i64 {
    i64::from(value.to_bits() >> 15)
}

#[test]
fn a_mapping_holds_a_rank_feature_field() {
    let m = mapping(MAPPING).expect("mapping");
    assert_eq!(m.to_json(), MAPPING);
    let e = mapping(r#"{"properties":{"f":{"type":"rank_feature","foo":1}}}"#).unwrap_err();
    assert!(
        e.reason
            .contains("unknown parameter [foo] on mapper [f] of type [rank_feature]"),
        "{e:?}"
    );
    let e = m
        .merge(
            &mapping(
                r#"{"properties":{"pr":{"type":"rank_feature","positive_score_impact":false}}}"#,
            )
            .expect("update"),
        )
        .unwrap_err();
    assert!(
        e.reason
            .contains("Cannot update parameter [positive_score_impact] from [true] to [false]"),
        "{e:?}"
    );
    // `_feature` is mapper-extras' metadata field.
    let e = mapping(r#"{"properties":{"_feature":{"type":"keyword"}}}"#).unwrap_err();
    assert!(
        e.reason
            .contains("Field [_feature] is defined more than once"),
        "{e:?}"
    );
    // `meta` may change.
    m.merge(
        &mapping(r#"{"properties":{"pr":{"type":"rank_feature","meta":{"a":"b"}}}}"#)
            .expect("update"),
    )
    .expect("merged");
}

#[test]
fn a_value_is_one_feature_term_at_its_encoded_frequency() {
    let dir = index(&[
        r#"{"pr":2.5,"o":{"neg":4}}"#,
        r#"{"pr":"7","k":"x"}"#,
        r#"{"pr":null,"o":{"neg":[]},"k":"y"}"#,
    ]);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let infos = &segment.field_infos().fields;
    let feature = infos
        .iter()
        .find(|f| f.name == "_feature")
        .expect("_feature");
    assert_eq!(feature.index_options, IndexOptions::DocsAndFreqs);
    assert!(feature.omit_norms);
    // The field itself adds nothing: no field of its own, no `_field_names`.
    assert!(!infos.iter().any(|f| f.name == "pr" || f.name == "o.neg"));
    assert_eq!(segment.doc_freq("_field_names", b"pr").expect("df"), 0);
    let stats = |term: &str| {
        (
            segment.doc_freq("_feature", term.as_bytes()).expect("df"),
            segment
                .total_term_freq("_feature", term.as_bytes())
                .expect("ttf"),
        )
    };
    assert_eq!(stats("pr"), (2, freq(2.5) + freq(7.0)));
    // `positive_score_impact: false` indexes `1 / value`.
    assert_eq!(stats("o.neg"), (1, freq(0.25)));
}

#[test]
fn refused_values_carry_java_s_messages() {
    let refused = |source: &str| -> MappingError { parse(source).unwrap_err() };
    let wrapped = |e: &MappingError, field: &str| {
        assert_eq!(e.ty, "mapper_parsing_exception");
        assert!(
            e.reason.starts_with(&format!(
                "failed to parse field [{field}] of type [rank_feature] in document with id '1'."
            )),
            "{e:?}"
        );
    };
    let e = refused(r#"{"_feature":"pr"}"#);
    assert!(
        e.reason
            .starts_with("failed to parse field [_feature] of type [_feature]"),
        "{e:?}"
    );
    assert_eq!(
        e.caused_by.expect("caused by").reason,
        "Field [_feature] is a metadata field and cannot be added inside a document. Use the index API request parameters."
    );
    let e = refused(r#"{"pr":[1,2]}"#);
    wrapped(&e, "pr");
    let cause = e.caused_by.expect("caused by");
    assert_eq!(cause.ty, "illegal_argument_exception");
    assert_eq!(
        cause.reason,
        "[rank_feature] fields do not support indexing multiple values for the same field [pr] in the same document"
    );
    // The second value is refused before it is checked.
    let e = refused(r#"{"pr":[1,0]}"#);
    assert!(
        e.caused_by
            .expect("caused by")
            .reason
            .starts_with("[rank_feature] fields do not support")
    );
    let cases = [
        (
            r#"{"pr":"abc"}"#,
            "number_format_exception",
            "For input string: \"abc\"",
        ),
        (r#"{"pr":" "}"#, "number_format_exception", "empty String"),
        (
            r#"{"pr":true}"#,
            "input_coercion_exception",
            "Current token (VALUE_TRUE) not numeric, cannot use numeric value accessors",
        ),
        (
            r#"{"pr":"Infinity"}"#,
            "illegal_argument_exception",
            "featureValue must be finite, got: Infinity for feature pr on field _feature",
        ),
        (
            r#"{"pr":0}"#,
            "illegal_argument_exception",
            "featureValue must be a positive normal float, got: 0.0 for feature pr on field _feature which is less than the minimum positive normal float: 1.17549435E-38",
        ),
        (
            r#"{"pr":-1.5}"#,
            "illegal_argument_exception",
            "featureValue must be a positive normal float, got: -1.5 for feature pr on field _feature which is less than the minimum positive normal float: 1.17549435E-38",
        ),
        // `1 / 0`.
        (
            r#"{"o":{"neg":0}}"#,
            "illegal_argument_exception",
            "featureValue must be finite, got: Infinity for feature o.neg on field _feature",
        ),
    ];
    for (source, ty, reason) in cases {
        let e = refused(source);
        let field = if source.contains("neg") {
            "o.neg"
        } else {
            "pr"
        };
        wrapped(&e, field);
        let cause = e.caused_by.expect("caused by");
        assert_eq!(cause.ty, ty, "{source}");
        assert!(cause.reason.starts_with(reason), "{source}: {cause:?}");
    }
}
