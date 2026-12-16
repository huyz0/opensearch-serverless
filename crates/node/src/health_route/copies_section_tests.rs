//! Tests for how the copies section joins its parts.

use super::copies_section;

// docs/specs/ebs-repair AC-6
#[test]
fn the_repair_joins_the_gates_section_or_stands_alone() {
    let repair = || Some("{\"pending\":1}".to_owned());
    let none = [("repair", None), ("peer_reads", None)];
    assert_eq!(copies_section(None, &none), None);
    let gates = Some("{\"mode\":\"off\"}".to_owned());
    assert_eq!(copies_section(gates.clone(), &none), gates);
    let one = [("repair", repair()), ("peer_reads", None)];
    assert_eq!(
        copies_section(Some("{\"mode\":\"off\",\"x\":{}}".to_owned()), &one).as_deref(),
        Some("{\"mode\":\"off\",\"x\":{},\"repair\":{\"pending\":1}}")
    );
    assert_eq!(
        copies_section(None, &one).as_deref(),
        Some("{\"repair\":{\"pending\":1}}")
    );
    assert_eq!(
        copies_section(Some("{}".to_owned()), &one).as_deref(),
        Some("{\"repair\":{\"pending\":1}}")
    );
}

// docs/specs/ebs-peer-reads AC-7
#[test]
fn the_peer_reads_join_the_section_beside_the_repair() {
    let both = [
        ("repair", Some("{\"pending\":1}".to_owned())),
        ("peer_reads", Some("{\"calls\":2}".to_owned())),
    ];
    assert_eq!(
        copies_section(Some("{\"mode\":\"off\"}".to_owned()), &both).as_deref(),
        Some("{\"mode\":\"off\",\"repair\":{\"pending\":1},\"peer_reads\":{\"calls\":2}}")
    );
    assert_eq!(
        copies_section(None, &both[1..]).as_deref(),
        Some("{\"peer_reads\":{\"calls\":2}}")
    );
}
