//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use oss_reader::search::{SortValue as Engine, SortValues};
use oss_reader::search_sort_shape::{KeyFormat, KeyShape, MergeMissing, MergeType};
use oss_stock_wire::search::{MissingValue, SortField, SortValue};
use oss_stock_wire::{DocValueFormat, GenericValue};

use super::{max_score, sorted};

fn shape(field: Option<&str>, ty: MergeType, missing: MergeMissing, format: KeyFormat) -> KeyShape {
    KeyShape {
        field: field.map(str::to_owned),
        ty,
        missing,
        reverse: false,
        format,
    }
}

fn values(v: Vec<Engine>) -> SortValues {
    v.into_iter().collect()
}

#[test]
fn each_key_is_written_as_its_plain_field_format_and_typed_values() {
    let shapes = [
        shape(None, MergeType::Score, MergeMissing::None, KeyFormat::Raw),
        shape(
            Some("n"),
            MergeType::Long,
            MergeMissing::Long(i64::MAX),
            KeyFormat::Raw,
        ),
        shape(
            Some("i"),
            MergeType::Int,
            MergeMissing::Int(i32::MIN),
            KeyFormat::Raw,
        ),
        shape(
            Some("b"),
            MergeType::Int,
            MergeMissing::Int(i32::MAX),
            KeyFormat::Boolean,
        ),
        shape(
            Some("t"),
            MergeType::String,
            MergeMissing::StringLast,
            KeyFormat::Raw,
        ),
        shape(
            Some("a"),
            MergeType::String,
            MergeMissing::StringFirst,
            KeyFormat::Ip,
        ),
        shape(
            Some("d"),
            MergeType::Double,
            MergeMissing::Double(1.5),
            KeyFormat::Raw,
        ),
        shape(
            Some("f"),
            MergeType::Float,
            MergeMissing::Float(2.5),
            KeyFormat::Raw,
        ),
        shape(
            Some("ts"),
            MergeType::Long,
            MergeMissing::Long(i64::MIN),
            KeyFormat::Date,
        ),
        shape(None, MergeType::Doc, MergeMissing::None, KeyFormat::Raw),
    ];
    let hits = [values(vec![
        Engine::Score(1.25),
        Engine::Long(-3),
        Engine::Long(7),
        Engine::Long(1),
        Engine::Term(Some(b"x".to_vec())),
        Engine::Ip(None),
        Engine::Double(0.5),
        Engine::Float(0.25),
        Engine::Long(1_577_836_800_000),
        Engine::Long(4),
    ])];
    let got = sorted(&shapes, hits.to_vec()).expect("typed");
    assert_eq!(
        got.values,
        [vec![
            SortValue::Float(1.25),
            SortValue::Long(-3),
            SortValue::Int(7),
            SortValue::Int(1),
            SortValue::Bytes(b"x".to_vec()),
            SortValue::Null,
            SortValue::Double(0.5),
            SortValue::Float(0.25),
            SortValue::Long(1_577_836_800_000),
            SortValue::Int(4),
        ]]
    );
    let field = |name: Option<&str>, sort_type, missing| SortField {
        field: name.map(str::to_owned),
        sort_type,
        missing,
        reverse: false,
    };
    let value = |v| MissingValue::Value(v);
    assert_eq!(
        got.fields,
        [
            field(None, 0, value(GenericValue::Null)),
            field(Some("n"), 5, value(GenericValue::Long(i64::MAX))),
            field(Some("i"), 3, value(GenericValue::Int(i32::MIN))),
            field(Some("b"), 3, value(GenericValue::Int(i32::MAX))),
            field(Some("t"), 2, MissingValue::StringLast),
            field(Some("a"), 2, MissingValue::StringFirst),
            field(Some("d"), 6, value(GenericValue::Double(1.5))),
            field(Some("f"), 4, value(GenericValue::Float(2.5))),
            field(Some("ts"), 5, value(GenericValue::Long(i64::MIN))),
            field(None, 1, value(GenericValue::Null)),
        ]
    );
    assert_eq!(got.formats[0], DocValueFormat::Raw);
    assert_eq!(got.formats[3], DocValueFormat::Boolean);
    assert_eq!(got.formats[5], DocValueFormat::Ip);
    assert!(matches!(
        &got.formats[8],
        DocValueFormat::DateTime { pattern, zone, resolution: 0, .. }
            if pattern.ends_with("epoch_millis") && zone == "Z"
    ));
}

#[test]
fn a_value_of_another_type_or_count_is_refused() {
    let long = [shape(
        Some("n"),
        MergeType::Long,
        MergeMissing::Long(0),
        KeyFormat::Raw,
    )];
    assert!(sorted(&long, vec![values(vec![Engine::Double(1.0)])]).is_err());
    assert!(sorted(&long, vec![values(vec![])]).is_err());
    let int = [shape(
        Some("i"),
        MergeType::Int,
        MergeMissing::Int(0),
        KeyFormat::Raw,
    )];
    assert!(
        sorted(
            &int,
            vec![values(vec![Engine::Long(i64::from(i32::MAX) + 1)])]
        )
        .is_err()
    );
    let empty = sorted(&int, Vec::new()).expect("no hits");
    assert!(empty.values.is_empty());
    assert_eq!(empty.fields.len(), 1);
}

#[test]
fn a_boolean_without_a_value_answers_the_int_edge_its_long_stands_for() {
    // Seen on the rig: a `boolean` key's missing document held `Long::MAX`.
    let b = [shape(
        Some("b"),
        MergeType::Int,
        MergeMissing::Int(i32::MAX),
        KeyFormat::Boolean,
    )];
    let hits = [
        values(vec![Engine::Long(i64::MAX)]),
        values(vec![Engine::Long(i64::MIN)]),
    ];
    let got = sorted(&b, hits.to_vec()).expect("typed");
    assert_eq!(
        got.values,
        [
            vec![SortValue::Int(i32::MAX)],
            vec![SortValue::Int(i32::MIN)]
        ]
    );
}

#[test]
fn the_bytes_a_hits_values_hold_count_their_terms() {
    let one = std::mem::size_of::<SortValue>();
    assert_eq!(super::value_bytes(&[]), 0);
    assert_eq!(super::value_bytes(&[SortValue::Long(1)]), one);
    assert_eq!(
        super::value_bytes(&[SortValue::Bytes(vec![0; 100]), SortValue::Null]),
        100 + 2 * one
    );
}

#[test]
fn the_best_score_is_the_first_key_only_when_the_sort_starts_by_descending_score() {
    let score = shape(None, MergeType::Score, MergeMissing::None, KeyFormat::Raw);
    let n = shape(
        Some("n"),
        MergeType::Long,
        MergeMissing::Long(0),
        KeyFormat::Raw,
    );
    let hits = || vec![values(vec![Engine::Score(3.5), Engine::Long(1)])];
    let first = sorted(&[score.clone(), n.clone()], hits()).expect("typed");
    assert_eq!(max_score(&first), Some(3.5));
    let ascending = KeyShape {
        reverse: true,
        ..score.clone()
    };
    let up = sorted(&[ascending, n.clone()], hits()).expect("typed");
    assert_eq!(max_score(&up), None);
    let by_field = sorted(
        &[n, score],
        vec![values(vec![Engine::Long(1), Engine::Score(3.5)])],
    )
    .expect("typed");
    assert_eq!(max_score(&by_field), None);
    let empty = sorted(
        &[shape(
            None,
            MergeType::Score,
            MergeMissing::None,
            KeyFormat::Raw,
        )],
        Vec::new(),
    )
    .expect("none");
    assert_eq!(max_score(&empty), None);
}
