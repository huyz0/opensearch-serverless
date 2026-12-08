//! Tests of field masking in a returned source; compiled only under `#[cfg(test)]`.

use super::*;

/// BLAKE2b-256 of "abc" (RFC 7693 appendix style vector), unsalted.
const ABC: &str = "bddd813c634239723171ef3fee98579b94964e3bb1cb3e427262c8c068d52319";

fn masked(source: &str, fields: &[&str], salt: &str) -> String {
    let f = SourceFilter {
        masked: fields.iter().map(|s| (*s).to_owned()).collect(),
        salt: salt.to_owned(),
        ..SourceFilter::default()
    };
    let mut out = Vec::new();
    crate::fetch::source_filter::write_filtered(&mut out, &f, source.as_bytes()).expect("writes");
    String::from_utf8(out).expect("utf8")
}

#[test]
fn masked_digests_match_blake2b_256_with_the_salt() {
    assert_eq!(digest("", "abc"), ABC);
    // The salt goes first: salt "a" and value "bc" is the digest of "abc".
    assert_eq!(digest("a", "bc"), ABC);
    assert_eq!(
        masked(r#"{"s":"abc","o":"x"}"#, &["s"], ""),
        format!(r#"{{"s":"{ABC}","o":"x"}}"#)
    );
    // A number is hashed as stored, a boolean as its word.
    assert_eq!(
        masked(r#"{"n":1.0E10}"#, &["n"], ""),
        format!(r#"{{"n":"{}"}}"#, digest("", "1.0E10"))
    );
    assert_eq!(
        masked(r#"{"b":true}"#, &["b"], ""),
        format!(r#"{{"b":"{}"}}"#, digest("", "true"))
    );
}

#[test]
fn masked_paths_cover_arrays_nesting_and_dotted_keys() {
    let h = |v: &str| digest("", v);
    // null and empty containers stay.
    assert_eq!(
        masked(r#"{"a":null,"b":{},"c":[]}"#, &["a", "b", "c"], ""),
        r#"{"a":null,"b":{},"c":[]}"#
    );
    // A masked object masks every scalar under it; arrays element by element.
    assert_eq!(
        masked(r#"{"p":{"q":"x","r":[1,"y"]},"k":"z"}"#, &["p"], ""),
        format!(
            r#"{{"p":{{"q":"{}","r":["{}","{}"]}},"k":"z"}}"#,
            h("x"),
            h("1"),
            h("y")
        )
    );
    // A nested path, in each object of an array.
    assert_eq!(
        masked(r#"{"u":[{"ssn":"1","n":"a"},{"ssn":"2"}]}"#, &["u.ssn"], ""),
        format!(
            r#"{{"u":[{{"n":"a","ssn":"{}"}},{{"ssn":"{}"}}]}}"#,
            h("1"),
            h("2")
        )
    );
    // A key holding a dot matches by its full dotted path, and a parent covers it.
    assert_eq!(
        masked(r#"{"a.b":"x","c":"y"}"#, &["a.b"], ""),
        format!(r#"{{"c":"y","a.b":"{}"}}"#, h("x"))
    );
    assert_eq!(
        masked(r#"{"a.b":"x"}"#, &["a"], ""),
        format!(r#"{{"a.b":"{}"}}"#, h("x"))
    );
    // A name that is only a prefix of a key does not match it.
    assert_eq!(masked(r#"{"ab":"x"}"#, &["a"], ""), r#"{"ab":"x"}"#);
}

#[test]
fn hidden_wins_over_masked() {
    let f = SourceFilter {
        masked: vec!["s".to_owned()],
        excludes: vec!["s".to_owned()],
        ..SourceFilter::default()
    };
    let mut out = Vec::new();
    crate::fetch::source_filter::write_filtered(&mut out, &f, br#"{"s":"abc","o":1}"#)
        .expect("writes");
    assert_eq!(String::from_utf8(out).expect("utf8"), r#"{"o":1}"#);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_named_algorithm_hashes_the_salt_then_the_value() {
    use sha2::{Digest as _, Sha256, Sha512};
    let want256 = hex(&Sha256::digest(b"sabc"));
    let want512 = hex(&Sha512::digest(b"sabc"));
    assert_eq!(
        masked(
            r#"{"a":"abc","b":"abc"}"#,
            &["a::SHA-256", "b::SHA-512"],
            "s"
        ),
        format!(r#"{{"a":"{want256}","b":"{want512}"}}"#)
    );
}

#[test]
fn a_regex_entry_replaces_matches_in_the_text_and_leaves_the_rest() {
    assert_eq!(
        masked(
            r#"{"card":"1234-5678-9012-3456","n":"x"}"#,
            &[r"card::/\d{4}-\d{4}-\d{4}-(\d{4})/::XXXX-XXXX-XXXX-$1"],
            "s"
        ),
        r#"{"card":"XXXX-XXXX-XXXX-3456","n":"x"}"#
    );
    // A number is matched by its text; every array element is rewritten.
    assert_eq!(
        masked(r#"{"v":[12,"a1"]}"#, &[r"v::/\d/::#"], ""),
        "{\"v\":[\"##\",\"a#\"]}"
    );
}

#[test]
fn a_wildcard_field_name_masks_every_path_it_matches() {
    let h = |v: &str| digest("", v);
    assert_eq!(
        masked(r#"{"pii":{"ssn":"1","dob":"2"},"ok":"3"}"#, &["pii.*"], ""),
        format!(
            r#"{{"pii":{{"dob":"{}","ssn":"{}"}},"ok":"3"}}"#,
            h("2"),
            h("1")
        )
    );
    assert_eq!(
        masked(r#"{"a1":"x","a22":"y"}"#, &["a?"], ""),
        format!(r#"{{"a1":"{}","a22":"y"}}"#, h("x"))
    );
}

#[test]
fn an_entry_that_cannot_be_compiled_masks_by_the_default_digest_never_raw() {
    // A regex the engine refuses (a back-reference) must not show the value.
    let out = masked(r#"{"a":"x"}"#, &[r"a::/(x)\1/::y"], "");
    assert_eq!(out, format!(r#"{{"a":"{}"}}"#, digest("", "x")));
}

#[test]
fn the_first_entry_for_a_path_wins() {
    let h = hex(&<sha2::Sha256 as sha2::Digest>::digest(b"x"));
    assert_eq!(
        masked(r#"{"a":"x"}"#, &["a::SHA-256", "a"], ""),
        format!(r#"{{"a":"{h}"}}"#)
    );
}

#[test]
fn a_regex_that_finds_nothing_never_exposes_a_value_a_later_digest_masks() {
    let h = digest("", "abc");
    assert_eq!(
        masked(
            r#"{"pii":{"ssn":"abc"}}"#,
            &[r"pii.*::/\d/::x", "pii.ssn"],
            ""
        ),
        format!(r#"{{"pii":{{"ssn":"{}"}}}}"#, digest("", "abc"))
    );
    // The regex rewrites first when it matches, then the digest masks the result.
    let want = digest("", "ab#");
    assert_eq!(
        masked(
            r#"{"pii":{"ssn":"ab1"}}"#,
            &[r"pii.*::/\d/::#", "pii.ssn"],
            ""
        ),
        format!(r#"{{"pii":{{"ssn":"{want}"}}}}"#)
    );
    assert_ne!(h, want);
}
