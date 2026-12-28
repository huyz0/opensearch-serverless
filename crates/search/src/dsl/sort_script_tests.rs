//! Tests of the `_script` sort parser; compiled only under `#[cfg(test)]`.

use super::sort::SortKey;
use crate::dsl::parse_chunks;

const SCRIPT: &str = r#""script":{"lang":"expression","source":"1"}"#;

fn keys(inner: &str) -> Vec<SortKey> {
    let body = format!(r#"{{"sort":[{{"_script":{{{inner}}}}}]}}"#);
    match parse_chunks([body.as_bytes()]) {
        Ok(s) => s.sort,
        Err(e) => panic!("refused {}", e.into_failure().reason),
    }
}

fn reason(inner: &str) -> String {
    let body = format!(r#"{{"sort":[{{"_script":{{{inner}}}}}]}}"#);
    match parse_chunks([body.as_bytes()]) {
        Err(e) => e.into_failure().reason,
        Ok(s) => panic!("parsed {s:?}"),
    }
}

#[test]
fn a_number_script_sorts_ascending_unless_it_says_otherwise() {
    let got = keys(&format!(r#""type":"number",{SCRIPT}"#));
    assert!(
        matches!(
            got.as_slice(),
            [SortKey::Script {
                ascending: true,
                ..
            }]
        ),
        "{got:?}"
    );
    let got = keys(&format!(r#"{SCRIPT},"order":"desc","type":"number""#));
    assert!(
        matches!(
            got.as_slice(),
            [SortKey::Script {
                ascending: false,
                ..
            }]
        ),
        "{got:?}"
    );
    // a second key after it is read too
    let body = format!(r#"{{"sort":[{{"_script":{{"type":"number",{SCRIPT}}}}},"_score"]}}"#);
    let sort = parse_chunks([body.as_bytes()]).expect("parses").sort;
    assert_eq!(sort.len(), 2, "{sort:?}");
}

#[test]
fn a_script_sort_that_is_not_a_number_or_lacks_a_part_is_refused() {
    assert!(
        reason(&format!(r#""type":"string",{SCRIPT}"#)).contains("[_script] sort of type [string]")
    );
    assert!(reason(SCRIPT).contains("requires a [type]"));
    assert!(reason(r#""type":"number""#).contains("requires a [script]"));
    assert!(reason(r#""type":"number","script":"doc['a'].value""#).contains("lang [expression]"));
}

#[test]
fn a_script_sort_names_the_options_it_does_not_serve() {
    for name in ["mode", "nested"] {
        let got = reason(&format!(r#""type":"number",{SCRIPT},"{name}":"min""#));
        assert!(got.contains(&format!("[_script] sort [{name}]")), "{got}");
    }
    let got = reason(&format!(r#""type":"number",{SCRIPT},"extra":1"#));
    assert!(got.contains("unknown field [extra]"), "{got}");
}
