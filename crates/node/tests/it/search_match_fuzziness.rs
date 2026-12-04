//! docs/specs/query-match-fuzziness: `fuzziness` on a `match` query through HTTP.

use crate::support::{request, start};

fn post(body: &str) -> (u16, String) {
    let node = start();
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

#[test]
fn a_misspelt_term_matches_with_fuzziness() {
    let (status, text) = post(r#"{"query":{"match":{"title":{"query":"quikc","fuzziness":1}}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{text}"
    );
    let (status, text) = post(r#"{"query":{"match":{"title":"quikc"}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
    let (status, text) = post(r#"{"query":{"match":{"title":{"query":"quikc","fuzziness":0}}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
}

#[test]
fn what_stays_refused_is_refused() {
    let (status, text) = post(
        r#"{"query":{"match":{"title":{"query":"quikc","fuzziness":1,"fuzzy_rewrite":"x"}}}}"#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("is not supported by this node yet"), "{text}");
}

/// docs/specs/query-multi-match-fuzziness AC-3.
#[test]
fn a_misspelt_term_matches_over_several_fields_with_fuzziness() {
    let total = |body: &str| {
        let (status, text) = post(body);
        assert_eq!(status, 200, "{text}");
        text
    };
    let fields = r#""fields":["title","tag"]"#;
    // A keyword's whole value, one transposition away.
    let text = total(&format!(
        r#"{{"query":{{"multi_match":{{"query":"anmial",{fields},"fuzziness":1}}}}}}"#
    ));
    assert!(
        text.contains(r#""total":{"value":3,"relation":"eq"}"#),
        "{text}"
    );
    // Without transpositions it is two edits away.
    let text = total(&format!(
        r#"{{"query":{{"multi_match":{{"query":"anmial",{fields},"fuzziness":1,"fuzzy_transpositions":false}}}}}}"#
    ));
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
    // A text field's analysed term, in most_fields.
    let text = total(&format!(
        r#"{{"query":{{"multi_match":{{"query":"quikc","type":"most_fields",{fields},"fuzziness":"AUTO"}}}}}}"#
    ));
    assert!(
        text.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{text}"
    );
    let text = total(&format!(
        r#"{{"query":{{"multi_match":{{"query":"quikc",{fields}}}}}}}"#
    ));
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
}

/// docs/specs/query-match-lenient AC-3.
#[test]
fn a_lenient_match_on_a_field_that_cannot_read_the_text_matches_nothing() {
    let (status, text) = post(r#"{"query":{"match":{"year":{"query":"abc","lenient":true}}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
    let (status, text) = post(r#"{"query":{"match":{"year":"abc"}}}"#);
    assert_eq!(status, 400, "{text}");
    // Beside a clause that matches, the search is served.
    let (status, text) = post(
        r#"{"query":{"bool":{"should":[{"match":{"title":"quick"}},{"match":{"year":{"query":"abc","lenient":true}}}]}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{text}"
    );
}
