//! Tests of `query_string` ranges over string fields, built over
//! `query_string_build_tests`'s mapping; compiled only under `#[cfg(test)]`.

use super::ok;

#[test]
fn a_range_of_strings_normalizes_its_bounds_by_the_field() {
    let terms = |field: &str, l: Option<&str>, u: Option<&str>, il: bool, iu: bool| {
        let v = |b: Option<&str>| b.map(|b| crate::dsl::Value::Str(b.to_owned()));
        format!(
            "{:?}",
            crate::lucene_range::terms(field, v(l).as_ref(), v(u).as_ref(), il, iu)
        )
    };
    let range = |q: &str| ok(&format!(r#"{{"query":"{q}"}}"#));
    // A text field's search analyzer lowercases each bound.
    assert_eq!(
        range("title:[Brown TO Fox}"),
        terms("title", Some("brown"), Some("fox"), true, false)
    );
    assert_eq!(
        range("title:>=Fox"),
        terms("title", Some("fox"), None, true, true)
    );
    assert_eq!(
        range("title:[* TO Fox]"),
        terms("title", None, Some("fox"), true, true)
    );
    // A keyword field's keeps it.
    assert_eq!(
        range("tag:{Brown TO Fox]"),
        terms("tag", Some("Brown"), Some("Fox"), false, true)
    );
    assert_eq!(
        range("tag:<Fox"),
        terms("tag", None, Some("Fox"), true, false)
    );
    // A named analyzer normalizes every field's bounds in place of its own.
    assert_eq!(
        ok(r#"{"query":"tag:[Brown TO Fox]","analyzer":"standard"}"#),
        terms("tag", Some("brown"), Some("fox"), true, true)
    );
    // So it does a keyword's regexp and fuzzy terms, not its prefix or
    // wildcard.
    let forced = |q: &str| ok(&format!(r#"{{"query":"{q}","analyzer":"standard"}}"#));
    assert!(
        forced("tag:/Ab.c/").contains("pattern: \"ab.c\""),
        "{}",
        forced("tag:/Ab.c/")
    );
    assert!(
        forced("tag:Abc~1").starts_with("tag:abc~1"),
        "{}",
        forced("tag:Abc~1")
    );
    assert!(
        forced("tag:Ab*").contains("tag:Ab*"),
        "{}",
        forced("tag:Ab*")
    );
    assert!(
        forced("tag:A?c").contains("[65, 63, 99]"),
        "{}",
        forced("tag:A?c")
    );
}
