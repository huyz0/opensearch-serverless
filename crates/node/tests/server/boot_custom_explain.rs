//! docs/specs/custom-analyzers: `_analyze` with `explain` over a custom analyzer.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_custom_analyzers::{CREATE, boot, call};
use oss_testkit::TempDir;

// AC-21
#[test]
fn explain_shows_each_stage_of_an_index_analyzer() {
    let dir = TempDir::new("boot-custom-explain");
    let node = boot(dir.path());
    assert_eq!(call(&node, "PUT", "/a", Some(CREATE)).status, 200);
    let r = call(
        &node,
        "POST",
        "/a/_analyze",
        Some(r#"{"analyzer":"folding","explain":true,"text":"The Café & Bar"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.text();
    assert!(
        body.starts_with(r#"{"detail":{"custom_analyzer":true,"charfilters":[{"name":"amp","filtered_text":["The Café and Bar"]}],"tokenizer":{"name":"whitespace","tokens":["#),
        "{body}"
    );
    // Each token filter's tokens, in the order the analyzer lists them.
    let names: Vec<usize> = ["\"lowercase\"", "\"asciifolding\"", "\"no_the\""]
        .iter()
        .map(|n| body.find(&format!("{{\"name\":{n}")).expect(n))
        .collect();
    assert!(names.windows(2).all(|w| w[0] < w[1]), "{body}");
    let after_lower = &body[names[0]..names[1]];
    assert!(after_lower.contains(r#""token":"café""#), "{body}");
    let after_fold = &body[names[1]..names[2]];
    assert!(
        after_fold.contains(r#""token":"cafe""#) && after_fold.contains(r#""token":"the""#),
        "{body}"
    );
    let last = &body[names[2]..];
    assert!(!last.contains(r#""token":"the""#), "{body}");
    assert!(last.contains(r#""token":"cafe""#), "{body}");
    // Stages without any char filter or token filter keep their empty arrays.
    let r = call(
        &node,
        "POST",
        "/_analyze",
        Some(r#"{"tokenizer":"whitespace","explain":true,"attributes":["bytes"],"text":"Ab"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.text(),
        r#"{"detail":{"custom_analyzer":true,"charfilters":[],"tokenizer":{"name":"whitespace","tokens":[{"token":"Ab","start_offset":0,"end_offset":2,"type":"word","position":0,"bytes":"[41 62]"}]},"tokenfilters":[]}}"#
    );
}

// AC-21
#[test]
fn explain_names_inline_definitions_and_marks_stemmed_tokens() {
    let dir = TempDir::new("boot-custom-explain-inline");
    let node = boot(dir.path());
    let r = call(
        &node,
        "POST",
        "/_analyze",
        Some(
            r#"{"tokenizer":"whitespace","filter":["lowercase",{"type":"stop","stopwords":["the"]},"porter_stem"],"explain":true,"text":"The Running"}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.text();
    assert!(
        body.contains(r#"{"name":"_anonymous_tokenfilter","tokens":["#),
        "{body}"
    );
    let stem = &body[body.find(r#"{"name":"porter_stem""#).expect("stem stage")..];
    assert!(
        stem.contains(r#""token":"run""#) && stem.contains(r#""keyword":false"#),
        "{body}"
    );
    let stop = &body[..body.find(r#"{"name":"porter_stem""#).expect("stem stage")];
    assert!(!stop.contains(r#""keyword":"#), "{body}");
}
