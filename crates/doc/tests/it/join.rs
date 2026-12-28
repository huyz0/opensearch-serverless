//! docs/specs/field-join AC-1 and AC-2: the `join` field in a mapping and
//! in a document, as `ParentJoinFieldMapper` and `ParentIdFieldMapper`
//! (modules/parent-join) map and index it. Expected terms come from the
//! mappers' definitions: the relation name in the field, a parent's own
//! `_id` or a child's parent id in `<field>#<parent name>`.

use lucene_codecs::field_infos::{DocValuesType, IndexOptions};
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use oss_doc::document::{self, FieldValue};
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::{Mapping, MappingError};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

/// `question` has children `answer`, which has children `comment` and
/// `vote`... and `c2`: Java's `HashSet` iterates `vote` before `c2`.
const MAPPING: &str = r#"{"properties":{"j":{"type":"join","relations":{"question":"answer","answer":["c2","vote"]}},"k":{"type":"keyword"}}}"#;

const WRITTEN: &str = r#"{"properties":{"j":{"type":"join","eager_global_ordinals":true,"relations":{"question":"answer","answer":["vote","c2"]}},"k":{"type":"keyword"}}}"#;

fn mapping(json: &str) -> Result<Mapping, MappingError> {
    Mapping::parse(json.as_bytes())
}

fn parse(
    id: &str,
    routing: Option<&str>,
    source: &str,
) -> Result<Vec<(String, FieldValue)>, MappingError> {
    let m = mapping(MAPPING).expect("mapping");
    document::parse_routed(&m, id, routing, source.as_bytes()).map(|d| d.fields)
}

fn root_cause(e: &MappingError) -> &MappingError {
    e.caused_by.as_deref().map_or(e, root_cause)
}

#[test]
fn a_mapping_holds_one_join_field() {
    let m = mapping(MAPPING).expect("mapping");
    assert_eq!(m.to_json(), WRITTEN);
    assert_eq!(mapping(WRITTEN).expect("again").to_json(), WRITTEN);
    let bare = mapping(r#"{"properties":{"j":{"type":"join"}}}"#).expect("bare");
    assert_eq!(
        bare.to_json(),
        r#"{"properties":{"j":{"type":"join","eager_global_ordinals":true,"relations":{}}}}"#
    );
    let refused = |json: &str| root_cause(&mapping(json).unwrap_err()).reason.clone();
    assert_eq!(
        refused(r#"{"properties":{"j":{"type":"join","meta":{"a":"b"}}}}"#),
        "Mapping definition for [j] has unsupported parameters:  [meta : {a=b}]"
    );
    assert_eq!(
        refused(r#"{"properties":{"o":{"properties":{"j":{"type":"join"}}}}}"#),
        "join field [o.j] cannot be added inside an object or in a multi-field"
    );
    assert_eq!(
        refused(r#"{"properties":{"k":{"type":"keyword","fields":{"j":{"type":"join"}}}}}"#),
        "join field [k.j] cannot be added inside an object or in a multi-field"
    );
    assert_eq!(
        refused(r#"{"properties":{"j":{"type":"join","relations":{"a":"c","b":"c"}}}}"#),
        "invalid definition for join field [j]:\n[[c] cannot have multiple parents]"
    );
    let e = mapping(r#"{"properties":{"j":{"type":"join"},"j2":{"type":"join"}}}"#).unwrap_err();
    assert_eq!(
        (root_cause(&e).ty, root_cause(&e).reason.as_str()),
        (
            "mapper_parsing_exception",
            "Field [_parent_join] is defined more than once"
        )
    );
    assert_eq!(
        refused(r#"{"properties":{"j":{"type":"join","relations":"a"}}}"#),
        "relations should be a hash but was of type: class java.lang.String"
    );
    assert_eq!(
        refused(r#"{"properties":{"j":{"type":"join","eager_global_ordinals":"no"}}}"#),
        "Failed to parse value [no] as only [true] or [false] are allowed."
    );
    let update = |json: &str| m.merge(&mapping(json).expect("update"));
    let conflict = |json: &str| update(json).unwrap_err().reason;
    assert_eq!(
        conflict(r#"{"properties":{"j":{"type":"join","relations":{"answer":["c2","vote"]}}}}"#),
        "Mapper for [j] conflicts with existing mapping:\n[cannot remove parent [question] in join field [j]]"
    );
    assert_eq!(
        conflict(
            r#"{"properties":{"j":{"type":"join","relations":{"question":"answer","answer":"vote"}}}}"#
        ),
        "Mapper for [j] conflicts with existing mapping:\n[cannot remove child [c2] in join field [j]]"
    );
    assert_eq!(
        conflict(
            r#"{"properties":{"j":{"type":"join","relations":{"question":"answer","answer":["c2","vote"],"vote":"x","y":"question"}}}}"#
        ),
        "Mapper for [j] conflicts with existing mapping:\n[cannot create parent [vote] from an existing child, cannot create child [question] from an existing parent]"
    );
    let e = update(r#"{"properties":{"j2":{"type":"join"}}}"#).unwrap_err();
    assert_eq!(
        (e.ty, e.reason.as_str()),
        (
            "mapper_parsing_exception",
            "Field [_parent_join] is defined more than once"
        )
    );
    // Twelve children: the table `HashMap.newHashMap(12)` makes, 16 buckets.
    // The order is what a JDK 21 `HashSet` printed for these names.
    let twelve: Vec<String> = (0..12).map(|i| format!("\"c{}x\"", i * 7)).collect();
    let many = mapping(&format!(
        r#"{{"properties":{{"j":{{"type":"join","relations":{{"p":[{}]}}}}}}}}"#,
        twelve.join(",")
    ))
    .expect("twelve children");
    assert!(
        many.to_json().contains(
            r#""p":["c70x","c28x","c7x","c63x","c77x","c56x","c0x","c42x","c21x","c49x","c35x","c14x"]"#
        ),
        "{}",
        many.to_json()
    );
    // A field named as a parent-id field, and the fields a join field adds
    // toward the total fields limit.
    let e = mapping(
        r#"{"properties":{"j":{"type":"join","relations":{"q":"a"}},"j#q":{"type":"keyword"}}}"#,
    )
    .unwrap_err();
    assert_eq!(
        (root_cause(&e).ty, root_cause(&e).reason.as_str()),
        (
            "mapper_parsing_exception",
            "Field [j#q] is defined more than once"
        )
    );
    assert_eq!(m.field_count(), 2 + 2 + 1);
    // A new parent and a new child of an existing parent may be added.
    let grown = update(
        r#"{"properties":{"j":{"type":"join","eager_global_ordinals":false,"relations":{"question":["answer","faq"],"answer":["c2","vote"],"other":"x"}}}}"#,
    )
    .expect("grown");
    assert!(
        grown
            .to_json()
            .contains(r#""eager_global_ordinals":false,"relations":{"question":["answer","faq"],"answer":["vote","c2"],"other":"x"}"#),
        "{}",
        grown.to_json()
    );
}

#[test]
fn a_document_indexes_its_relation_and_the_id_it_joins_on() {
    let key = |s: &str| FieldValue::JoinKey(s.to_owned());
    let at = |name: &str, s: &str| (name.to_owned(), key(s));
    assert_eq!(
        parse("q1", None, r#"{"j":"question"}"#).expect("parent"),
        vec![at("j#question", "q1"), at("j", "question")]
    );
    // `answer` is a child of `question` and the parent of `vote`.
    assert_eq!(
        parse("a1", Some("q1"), r#"{"j":{"name":"answer","parent":"q1"}}"#).expect("child"),
        vec![
            at("j#question", "q1"),
            at("j#answer", "a1"),
            at("j", "answer")
        ]
    );
    assert_eq!(
        parse(
            "v1",
            Some("r"),
            r#"{"k":"x","j":{"parent":7,"name":"vote"}}"#
        )
        .expect("number"),
        vec![
            ("k".to_owned(), FieldValue::Keyword("x".to_owned())),
            at("j#answer", "7"),
            at("j", "vote")
        ]
    );
    // One value in an array, and a fractional parent as Java's `Double.toString`.
    assert_eq!(
        parse("q2", None, r#"{"j":["question"]}"#).expect("array"),
        vec![at("j#question", "q2"), at("j", "question")]
    );
    assert_eq!(
        parse("v3", Some("r"), r#"{"j":{"name":"vote","parent":1.50}}"#).expect("float"),
        vec![at("j#answer", "1.5"), at("j", "vote")]
    );
    // The overlay's parse does not check routing.
    let m = mapping(MAPPING).expect("mapping");
    assert!(document::parse(&m, "v2", br#"{"j":{"name":"vote","parent":"a1"}}"#).is_ok());
}

#[test]
fn refused_values_carry_java_s_messages() {
    let refused = |routing: Option<&str>, source: &str| -> MappingError {
        let e = parse("1", routing, source).unwrap_err();
        assert_eq!(e.ty, "mapper_parsing_exception", "{e:?}");
        assert_eq!(e.reason, "failed to parse", "{e:?}");
        *e.caused_by.expect("caused by")
    };
    let cases = [
        (
            None,
            r#"{"j":"nope"}"#,
            "illegal_argument_exception",
            "unknown join name [nope] for field [j]",
        ),
        (
            Some("r"),
            r#"{"j":"answer"}"#,
            "illegal_argument_exception",
            "[parent] is missing for join field [j]",
        ),
        (
            Some(""),
            r#"{"j":{"name":"answer","parent":"q"}}"#,
            "illegal_argument_exception",
            "[routing] is missing for join field [j]",
        ),
        (
            None,
            r#"{"j":{"name":"answer","parent":"q"}}"#,
            "illegal_argument_exception",
            "[routing] is missing for join field [j]",
        ),
        (
            None,
            r#"{"j":{"name":"question","x":"q"}}"#,
            "illegal_argument_exception",
            "unknown field name [x] in join field [j]",
        ),
        (
            None,
            r#"{"j":{"name":"question","x":1}}"#,
            "illegal_argument_exception",
            "unknown field name [x] in join field [j]",
        ),
        (
            None,
            r#"{"j":true}"#,
            "illegal_state_exception",
            "[null] expected START_OBJECT or VALUE_STRING but was: VALUE_BOOLEAN",
        ),
        (
            None,
            r#"{"j":null}"#,
            "illegal_state_exception",
            "[null] expected START_OBJECT or VALUE_STRING but was: VALUE_NULL",
        ),
        (
            None,
            r#"{"j":1}"#,
            "illegal_state_exception",
            "[null] expected START_OBJECT or VALUE_STRING but was: VALUE_NUMBER",
        ),
        (
            None,
            r#"{"j":["question","question"]}"#,
            "illegal_argument_exception",
            "DocValuesField \"j#question\" appears more than once in this document (only one value is allowed per field)",
        ),
    ];
    for (routing, source, ty, reason) in cases {
        let cause = refused(routing, source);
        assert_eq!((cause.ty, cause.reason.as_str()), (ty, reason), "{source}");
    }
    // A copy into a join field is not a plain field's.
    let m = mapping(r#"{"properties":{"j":{"type":"join","relations":{"a":"b"}},"k":{"type":"keyword","copy_to":"j"}}}"#)
        .expect("mapping");
    let e = document::parse(&m, "1", br#"{"k":"a"}"#).unwrap_err();
    assert!(root_cause(&e).reason.contains("[copy_to]"), "{e:?}");
}

#[test]
fn the_terms_are_untokenized_with_sorted_doc_values() {
    let m = mapping(MAPPING).expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut indexer = Indexer::new();
    let docs = [
        ("q1", None, r#"{"j":"question"}"#),
        ("a1", Some("q1"), r#"{"j":{"name":"answer","parent":"q1"}}"#),
        ("a2", Some("q1"), r#"{"j":{"name":"answer","parent":"q1"}}"#),
    ];
    for (id, routing, source) in docs {
        let parsed = document::parse_routed(&m, id, routing, source.as_bytes()).expect("parsed");
        let meta = Meta {
            id,
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source: source.as_bytes(),
        };
        let doc = indexer
            .document_routed(&mut w, &m, &parsed, &meta, routing)
            .expect("doc");
        w.add_explicit_documents(vec![doc]).expect("add");
    }
    w.commit().expect("commit");
    drop(w);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    for name in ["j", "j#question", "j#answer"] {
        let info = segment
            .field_infos()
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(info.index_options, IndexOptions::Docs, "{name}");
        assert!(info.omit_norms, "{name}");
        assert_eq!(info.doc_values_type, DocValuesType::Sorted, "{name}");
    }
    let df = |field: &str, term: &str| segment.doc_freq(field, term.as_bytes()).expect("df");
    assert_eq!(df("j", "question"), 1);
    assert_eq!(df("j", "answer"), 2);
    assert_eq!(df("j#question", "q1"), 3);
    assert_eq!(df("j#answer", "a1"), 1);
    assert_eq!(df("_field_names", "j"), 0);
}
