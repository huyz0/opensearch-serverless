//! Tests of the include-list field guard; compiled only under `#[cfg(test)]`.

use super::*;

fn mapping() -> Mapping {
    Mapping::from_json(
        r#"{"properties":{"name":{"type":"keyword"},"addr":{"properties":{"city":{"type":"keyword"},"zip":{"type":"keyword"}}},"filter":{"type":"keyword"},"secret":{"type":"text","fields":{"raw":{"type":"keyword"}}}}}"#,
    )
    .expect("mapping")
}

fn guard(include: &[&str], tokens: &[&str]) -> FieldGuard {
    FieldGuard {
        include: include.iter().map(|s| (*s).to_owned()).collect(),
        tokens: tokens.iter().map(|s| (*s).to_owned()).collect(),
    }
}

// docs/specs/security-parity AC-5.3
#[test]
fn a_request_naming_only_shown_fields_and_plain_words_passes() {
    let g = guard(
        &["name", "addr.city"],
        &["query", "term", "name", "addr.city", "hello", "size"],
    );
    assert!(g.verify(&mapping()).is_ok());
}

// docs/specs/security-parity AC-5.3
#[test]
fn a_hidden_field_a_parent_a_child_or_a_subfield_is_refused() {
    for token in [
        "secret",
        "secret.raw",
        "addr.zip",
        "addr",
        "filter",
        "s*",
        "*",
        "addr.z?p",
    ] {
        let g = guard(&["name", "addr.city"], &["term", token]);
        let e = g.verify(&mapping()).expect_err(token);
        assert_eq!(e.status, 403, "{token}");
    }
}

// docs/specs/security-parity AC-5.3
#[test]
fn a_hidden_field_named_like_a_query_keyword_is_still_refused() {
    let g = guard(&["name"], &["bool", "filter", "term"]);
    assert_eq!(g.verify(&mapping()).expect_err("filter").status, 403);
}

// docs/specs/security-parity AC-5.3
#[test]
fn an_unmapped_name_and_an_empty_include_pass_and_a_long_wildcard_does_not() {
    assert!(guard(&["name"], &["nowhere"]).verify(&mapping()).is_ok());
    assert!(guard(&[], &["secret"]).verify(&mapping()).is_ok());
    let long = "*".repeat(MAX_TOKEN + 1);
    assert!(guard(&["name"], &[&long]).verify(&mapping()).is_err());
    let plain = "x".repeat(MAX_TOKEN + 1);
    assert!(guard(&["name"], &[&plain]).verify(&mapping()).is_ok());
}

// docs/specs/security-parity AC-5.3
#[test]
fn an_alias_of_a_hidden_field_and_a_copy_target_are_hidden_too() {
    let m = Mapping::from_json(
        r#"{"properties":{"name":{"type":"keyword"},"secret":{"type":"keyword","copy_to":"all"},"all":{"type":"text"},"pub":{"type":"alias","path":"secret"},"nick":{"type":"alias","path":"name"}}}"#,
    )
    .expect("mapping");
    let shown = ["name", "pub", "nick", "all"];
    // An alias is refused when its target is hidden, though the list shows its name.
    assert_eq!(
        guard(&shown, &["pub"]).verify(&m).expect_err("pub").status,
        403
    );
    assert_eq!(
        guard(&shown, &["all"]).verify(&m).expect_err("all").status,
        403
    );
    assert!(guard(&shown, &["nick", "name"]).verify(&m).is_ok());
    // An alias the list does not show is refused even over a shown target.
    assert!(guard(&["name"], &["nick"]).verify(&m).is_err());
}
