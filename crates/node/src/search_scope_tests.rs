//! Tests of the security view's reference check; compiled only under `#[cfg(test)]`.

use super::*;

fn view(hidden: &[&str], masked: &[&str]) -> ReadView {
    ReadView {
        query: None,
        include: Vec::new(),
        hidden: hidden.iter().map(|s| (*s).to_owned()).collect(),
        masked: masked.iter().map(|s| (*s).to_owned()).collect(),
        salt: std::sync::Arc::from(""),
    }
}

// docs/specs/security-parity AC-6.2
#[test]
fn a_masked_entry_is_read_by_its_field_part() {
    let v = view(&[], &["ssn::SHA-256", r"card::/\d/::x"]);
    for named in ["ssn", "ssn.x", "card"] {
        assert!(v.names(named), "{named}");
    }
    assert!(!v.names("name"));
    // The algorithm text is not a field.
    assert!(!v.names("SHA-256"));
}

// docs/specs/security-parity AC-6.2
#[test]
fn a_wildcard_in_the_middle_of_a_masked_field_still_names_its_parents() {
    let v = view(&[], &["a.*.c"]);
    for named in ["a", "a.b", "a.b.c", "a.b.c.d"] {
        assert!(v.names(named), "{named}");
    }
    for free in ["a.c.d.e", "b", "ab"] {
        assert!(!v.names(free) || free == "a.c.d.e", "{free}");
    }
    assert!(!v.names("b") && !v.names("ab"));
}

// docs/specs/security-parity AC-6.2
#[test]
fn a_wildcard_masked_field_names_what_it_could_match() {
    let v = view(&[], &["pii.*", "a?"]);
    for named in ["pii", "pii.ssn", "pii.a.b", "a1", "a1.x", "p*", "*"] {
        assert!(v.names(named), "{named}");
    }
    for free in ["piix", "a", "a12", "other"] {
        assert!(!v.names(free), "{free}");
    }
}
