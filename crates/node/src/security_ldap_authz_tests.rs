//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

// docs/specs/security-parity AC-34
#[test]
fn skipped_names_match_whole_with_star_and_question_mark() {
    for (pattern, name) in [
        ("svc-*", "svc-ingest"),
        ("*", "anyone"),
        ("a?c", "abc"),
        ("*admin*", "the-admin-user"),
        ("a*b*c", "aXXbYYc"),
        ("", ""),
        ("**", ""),
    ] {
        assert!(wildcard(pattern, name), "{pattern} {name}");
    }
    for (pattern, name) in [
        ("svc-*", "my-svc-x"),
        ("a?c", "ac"),
        ("abc", "ABC"),
        ("a*b", "aXbY"),
        ("", "x"),
        ("?", ""),
    ] {
        assert!(!wildcard(pattern, name), "{pattern} {name}");
    }
    // A pattern that would explode under backtracking ends quickly.
    let t = std::time::Instant::now();
    assert!(!wildcard(
        &"*a".repeat(30),
        &"a".repeat(60).replace("aa", "ab")
    ));
    assert!(t.elapsed() < std::time::Duration::from_millis(200));
    assert_eq!(Kind::parse("cert"), Some(Kind::Cert));
    assert_eq!(Kind::parse("ldap"), None);
}
