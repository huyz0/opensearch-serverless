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
