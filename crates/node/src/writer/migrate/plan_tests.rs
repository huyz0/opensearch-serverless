use oss_doc::mapping::json::parse;
use oss_writer::bulk::Kind as Op;
use oss_writer::index::VersionType;

use super::{Change, plan};
use crate::writer::migrate::subset::{Kind, Subset};

fn kinds(field: &str) -> Option<Kind> {
    (field == "tenant").then_some(Kind::Keyword)
}

fn tenant_a() -> Subset {
    Subset::parse(&parse(br#"{"term":{"tenant":"a"}}"#).expect("json")).expect("query")
}

fn change<'a>(source: Option<&'a str>, seq_no: i64) -> Change<'a> {
    Change {
        id: "d1",
        routing: Some("r"),
        source,
        seq_no,
    }
}

#[test]
fn a_matching_document_is_indexed_at_its_sequence_number_plus_one() {
    let op = plan(
        &change(Some(r#"{"tenant":"a"}"#), 7),
        Some(&tenant_a()),
        &kinds,
        "t",
    )
    .expect("planned");
    assert_eq!(op.action.kind, Op::Index);
    assert_eq!(op.action.index.as_deref(), Some("t"));
    assert_eq!(op.action.id.as_deref(), Some("d1"));
    assert_eq!(op.action.routing.as_deref(), Some("r"));
    assert_eq!(op.action.expect.version, 8);
    assert_eq!(op.action.expect.version_type, VersionType::ExternalGte);
    assert_eq!(op.source, br#"{"tenant":"a"}"#);
}

#[test]
fn a_document_that_left_the_subset_is_deleted_in_the_target() {
    let op = plan(
        &change(Some(r#"{"tenant":"b"}"#), 9),
        Some(&tenant_a()),
        &kinds,
        "t",
    )
    .expect("planned");
    assert_eq!(op.action.kind, Op::Delete);
    assert_eq!(op.action.expect.version, 10);
    assert!(op.source.is_empty());
}

#[test]
fn a_delete_is_a_delete_and_no_subset_copies_everything() {
    let op = plan(&change(None, 3), Some(&tenant_a()), &kinds, "t").expect("planned");
    assert_eq!(op.action.kind, Op::Delete);
    let op = plan(&change(Some(r#"{"x":1}"#), 3), None, &kinds, "t").expect("planned");
    assert_eq!(op.action.kind, Op::Index);
}

#[test]
fn unparseable_source_is_refused_not_dropped() {
    assert!(plan(&change(Some("{"), 3), Some(&tenant_a()), &kinds, "t").is_err());
}

#[test]
fn a_record_with_no_sequence_number_is_refused() {
    assert!(
        plan(
            &change(Some(r#"{"tenant":"a"}"#), -2),
            Some(&tenant_a()),
            &kinds,
            "t"
        )
        .is_err()
    );
}
