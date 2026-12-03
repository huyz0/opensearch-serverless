//! docs/specs/query-percolate-slots AC-1 and AC-3 in part: the field's name
//! and how it is written. Compiled only under `#[cfg(test)]`.

use super::*;

fn node(name: Option<&str>) -> Percolate {
    Percolate {
        field: "query".to_owned(),
        documents: vec!["{}".to_owned()],
        name: name.map(str::to_owned),
        boost: 1.0,
    }
}

#[test]
fn the_field_is_bare_for_one_percolate_and_named_for_several() {
    assert_eq!(
        field_name(&node(Some("a")), true),
        "_percolator_document_slot"
    );
    assert_eq!(
        field_name(&node(Some("a")), false),
        "_percolator_document_slot_a"
    );
    assert_eq!(
        field_name(&node(None), false),
        "_percolator_document_slot_query"
    );
}

#[test]
fn slots_are_found_by_document_and_written_as_numbers() {
    let slots = Slots {
        by_doc: vec![(3, vec![0, 2]), (9, vec![1])],
    };
    assert_eq!(slots.of(3), Some(&[0, 2][..]));
    assert_eq!(slots.of(9), Some(&[1][..]));
    assert_eq!(slots.of(4), None);
    let mut out = Vec::new();
    write(&mut out, "_percolator_document_slot", &[0, 2]).expect("writes");
    assert_eq!(out, br#""_percolator_document_slot":[0,2]"#);
}
