//! docs/specs/analyze-api: `_analyze` end to end.

use crate::support::{Node, counts, request, start};

fn analyze(node: &Node, path: &str, body: &str) -> (u16, String) {
    let r = request(node.addr(), "POST", path, Some(body.as_bytes()));
    (r.status, r.text())
}

fn tok(t: &str, s: i32, e: i32, ty: &str, p: i32) -> String {
    format!(r#"{{"token":"{t}","start_offset":{s},"end_offset":{e},"type":"{ty}","position":{p}}}"#)
}

fn tokens(list: &[String]) -> String {
    format!(r#"{{"tokens":[{}]}}"#, list.join(","))
}

// AC-1
#[test]
fn the_standard_analyzer_lower_cases_words_and_types_them() {
    let node = start();
    let (status, body) = analyze(
        &node,
        "/_analyze",
        r#"{"text":"The Quick-Brown fox's 42 jumps"}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        tokens(&[
            tok("the", 0, 3, "<ALPHANUM>", 0),
            tok("quick", 4, 9, "<ALPHANUM>", 1),
            tok("brown", 10, 15, "<ALPHANUM>", 2),
            tok("fox's", 16, 21, "<ALPHANUM>", 3),
            tok("42", 22, 24, "<NUM>", 4),
            tok("jumps", 25, 30, "<ALPHANUM>", 5),
        ])
    );
    let (_, named) = analyze(
        &node,
        "/_analyze",
        r#"{"analyzer":"standard","text":"The Quick-Brown fox's 42 jumps"}"#,
    );
    assert_eq!(named, body);
}

// AC-2
#[test]
fn the_keyword_analyzer_makes_one_token_of_the_text() {
    let node = start();
    let (status, body) = analyze(
        &node,
        "/_analyze",
        r#"{"analyzer":"keyword","text":"The Quick fox"}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, tokens(&[tok("The Quick fox", 0, 13, "word", 0)]));
}

// AC-3
#[test]
fn an_array_of_texts_continues_positions_and_offsets_with_the_gaps() {
    let node = start();
    let text = r#"{"text":["a b","c"]}"#;
    let (_, body) = analyze(&node, "/_analyze", text);
    assert_eq!(
        body,
        tokens(&[
            tok("a", 0, 1, "<ALPHANUM>", 0),
            tok("b", 2, 3, "<ALPHANUM>", 1),
            tok("c", 4, 5, "<ALPHANUM>", 2),
        ])
    );
    let (status, body) = analyze(&node, "/compat-term/_analyze", text);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        tokens(&[
            tok("a", 0, 1, "<ALPHANUM>", 0),
            tok("b", 2, 3, "<ALPHANUM>", 1),
            tok("c", 4, 5, "<ALPHANUM>", 102),
        ])
    );
}

// AC-4
#[test]
fn a_missing_or_empty_text_is_refused() {
    let node = start();
    for body in ["", "{}", r#"{"text":[]}"#, r#"{"analyzer":"keyword"}"#] {
        let (status, answer) = analyze(&node, "/_analyze", body);
        assert_eq!(status, 400, "{body}: {answer}");
        assert!(
            answer.contains("action_request_validation_exception"),
            "{body}: {answer}"
        );
        assert!(
            answer.contains("Validation Failed: 1: text is missing;"),
            "{body}: {answer}"
        );
    }
}

// AC-5
#[test]
fn unknown_analyzers_and_unsupported_keys_are_refused() {
    let node = start();
    let (status, answer) = analyze(&node, "/_analyze", r#"{"analyzer":"nope","text":"a"}"#);
    assert_eq!(status, 400, "{answer}");
    assert!(
        answer.contains("failed to find global analyzer [nope]"),
        "{answer}"
    );
    let (status, answer) = analyze(
        &node,
        "/compat-term/_analyze",
        r#"{"analyzer":"nope","text":"a"}"#,
    );
    assert_eq!(status, 400, "{answer}");
    assert!(
        answer.contains("failed to find analyzer [nope]"),
        "{answer}"
    );
    {
        let body = r#"{"explain":true,"normalizer":"lowercase","text":"a"}"#;
        let (status, answer) = analyze(&node, "/_analyze", body);
        assert_eq!(status, 400, "{body}: {answer}");
        assert!(
            answer.contains("illegal_argument_exception"),
            "{body}: {answer}"
        );
        assert!(
            answer.contains("not supported by this node yet"),
            "{body}: {answer}"
        );
    }
}

// Stock Lucene analysis-common 10.5.1, using the factories in PreBuiltAnalyzers.
#[test]
fn preview_builtins_match_stock_tokens_and_storage_counts() {
    let node = start();
    assert_eq!(
        analyze(&node, "/compat-term/_analyze", r#"{"text":"warm"}"#).0,
        200
    );
    let before = counts(&node.store);
    for (name, expected) in [
        (
            "simple",
            vec![
                tok("the", 0, 3, "word", 0),
                tok("foo", 7, 10, "word", 1),
                tok("and", 14, 17, "word", 2),
                tok("u", 18, 19, "word", 3),
                tok("s", 20, 21, "word", 4),
                tok("a", 22, 23, "word", 5),
            ],
        ),
        (
            "whitespace",
            vec![
                tok("The", 0, 3, "word", 0),
                tok("😀", 4, 6, "word", 1),
                tok("Foo-42", 7, 13, "word", 2),
                tok("and", 14, 17, "word", 3),
                tok("U.S.A.", 18, 24, "word", 4),
            ],
        ),
        (
            "stop",
            vec![
                tok("foo", 7, 10, "word", 1),
                tok("u", 18, 19, "word", 3),
                tok("s", 20, 21, "word", 4),
            ],
        ),
        (
            "classic",
            vec![
                tok("foo-42", 7, 13, "<NUM>", 1),
                tok("usa", 18, 24, "<ACRONYM>", 3),
            ],
        ),
    ] {
        let query = format!(r#"{{"analyzer":"{name}","text":"The 😀 Foo-42 and U.S.A."}}"#);
        for (method, path) in [
            ("GET", "/_analyze"),
            ("POST", "/_analyze"),
            ("POST", "/compat-term/_analyze"),
        ] {
            let reply = request(node.addr(), method, path, Some(query.as_bytes()));
            assert_eq!(reply.status, 200, "{name}: {}", reply.text());
            assert_eq!(reply.text(), tokens(&expected), "{name}");
        }
        let detail = format!(
            r#"{{"analyzer":"{name}","text":"Foo","explain":true,"attributes":["bytes"]}}"#
        );
        let (status, text) = analyze(&node, "/_analyze", &detail);
        assert_eq!(status, 200, "{text}");
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["detail"]["custom_analyzer"], false);
        let shown = &result["detail"]["analyzer"];
        assert_eq!(shown["name"], name);
        assert_eq!(
            shown["tokens"][0]["bytes"],
            if name == "whitespace" {
                "[46 6f 6f]"
            } else {
                "[66 6f 6f]"
            }
        );
    }
    assert_eq!(counts(&node.store), before);
}

#[test]
fn preview_builtins_keep_stop_gaps_and_limits() {
    let node = start();
    let query = r#"{"analyzer":"stop","text":["Fox and","the Cat"]}"#;
    for (path, pos) in [("/_analyze", 3), ("/compat-term/_analyze", 103)] {
        assert_eq!(
            analyze(&node, path, query).1,
            tokens(&[tok("fox", 0, 3, "word", 0), tok("cat", 12, 15, "word", pos)])
        );
    }
    assert_eq!(analyze(&node, "/absent/_analyze", query).0, 404);
    let over = format!(
        r#"{{"analyzer":"whitespace","text":"{}"}}"#,
        "a ".repeat(10_001)
    );
    assert_eq!(analyze(&node, "/_analyze", &over).0, 500);
}

// AC-21
#[test]
fn explain_lists_the_tokens_of_a_built_in_analyzer_with_their_attributes() {
    let node = start();
    let (status, answer) = analyze(
        &node,
        "/_analyze",
        r#"{"explain":true,"analyzer":"standard","text":"Quick Fox"}"#,
    );
    assert_eq!(status, 200, "{answer}");
    assert!(
        answer.starts_with(
            r#"{"detail":{"custom_analyzer":false,"analyzer":{"name":"standard","tokens":["#
        ),
        "{answer}"
    );
    assert!(
        answer.contains(r#"{"token":"quick","start_offset":0,"end_offset":5,"type":"<ALPHANUM>","position":0,"bytes":"[71 75 69 63 6b]","positionLength":1,"termFrequency":1}"#),
        "{answer}"
    );
    // Only the attributes asked for.
    let (status, answer) = analyze(
        &node,
        "/_analyze",
        r#"{"explain":true,"attributes":["BYTES"],"text":"a"}"#,
    );
    assert_eq!(status, 200, "{answer}");
    assert!(answer.contains(r#""bytes":"[61]""#), "{answer}");
    assert!(!answer.contains("termFrequency"), "{answer}");
    // Attributes are an explain's.
    let (status, answer) = analyze(&node, "/_analyze", r#"{"attributes":["bytes"],"text":"a"}"#);
    assert_eq!(status, 400, "{answer}");
    assert!(
        answer.contains("action_request_validation_exception"),
        "{answer}"
    );
}

// AC-13
#[test]
fn a_field_needs_an_index() {
    let node = start();
    let (status, answer) = analyze(&node, "/_analyze", r#"{"field":"title","text":"a"}"#);
    assert_eq!(status, 400, "{answer}");
    assert!(answer.contains("[field] needs an index"), "{answer}");
}

// AC-6
#[test]
fn an_unknown_index_is_not_found_and_an_unknown_parameter_is_refused() {
    let node = start();
    let (status, answer) = analyze(&node, "/no-such-index/_analyze", r#"{"text":"a"}"#);
    assert_eq!(status, 404, "{answer}");
    assert!(answer.contains("index_not_found_exception"), "{answer}");
    let (status, answer) = analyze(&node, "/_analyze?text=a", r#"{"text":"a"}"#);
    assert_eq!(status, 400, "{answer}");
}

// AC-7
#[test]
fn more_than_the_token_limit_is_refused() {
    let node = start();
    let ok = vec!["w"; 10_000].join(" ");
    let (status, _) = analyze(&node, "/_analyze", &format!(r#"{{"text":"{ok}"}}"#));
    assert_eq!(status, 200);
    let over = vec!["w"; 10_001].join(" ");
    let (status, answer) = analyze(&node, "/_analyze", &format!(r#"{{"text":"{over}"}}"#));
    assert_eq!(status, 500, "{}", &answer[..answer.len().min(300)]);
    assert!(answer.contains("illegal_state_exception"), "{answer}");
    assert!(
        answer.contains("exceeded the allowed maximum of [10000]"),
        "{answer}"
    );
}

// AC-8
#[test]
fn get_and_post_answer_alike_and_a_warm_call_makes_no_request() {
    let node = start();
    let body = r#"{"text":"Hello World"}"#;
    let (status, post) = analyze(&node, "/compat-term/_analyze", body);
    assert_eq!(status, 200, "{post}");
    let warm = counts(&node.store);
    let get = request(
        node.addr(),
        "GET",
        "/compat-term/_analyze",
        Some(body.as_bytes()),
    );
    assert_eq!((get.status, get.text()), (200, post));
    assert_eq!(counts(&node.store), warm);
    let before = counts(&node.store);
    assert_eq!(analyze(&node, "/_analyze", body).0, 200);
    assert_eq!(counts(&node.store), before);
}

#[test]
fn core_options_normalizer_detail() {
    let node = start();
    let body = r#"{"explain":true,"normalizer":"lowercase","text":["Å😀","B"]}"#;
    let actual = analyze(&node, "/compat-term/_analyze", body);
    assert_eq!(actual,(200,r#"{"detail":{"custom_analyzer":false,"analyzer":{"name":"lowercase","tokens":[{"token":"å😀","start_offset":0,"end_offset":3,"type":"word","position":0,"bytes":"[c3 a5 f0 9f 98 80]","positionLength":1,"termFrequency":1},{"token":"b","start_offset":4,"end_offset":5,"type":"word","position":1,"bytes":"[62]","positionLength":1,"termFrequency":1}]}}}"#.to_owned()));
    let warm = counts(&node.store);
    assert_eq!(analyze(&node, "/compat-term/_analyze", body), actual);
    assert_eq!(counts(&node.store), warm);
}

#[test]
fn core_options_pattern_fingerprint() {
    let node = start();
    assert_eq!(
        analyze(&node, "/compat-term/_analyze", r#"{"text":"warm"}"#).0,
        200
    );
    let before = counts(&node.store);
    for (path, gap) in [("/_analyze", 0), ("/compat-term/_analyze", 100)] {
        for (name, expected) in [
            (
                "pattern",
                vec![
                    tok("t", 1, 2, "word", 0),
                    tok("z_1", 4, 7, "word", 1),
                    tok("a", 8, 9, "word", 2),
                    tok("a", 10, 11, "word", 3),
                    tok("c", 12, 13, "word", 4 + gap),
                ],
            ),
            (
                "fingerprint",
                vec![
                    tok("a ete z_1", 0, 11, "fingerprint", 0),
                    tok("c", 12, 13, "fingerprint", 2 + gap),
                ],
            ),
        ] {
            let body = format!(r#"{{"analyzer":"{name}","text":["Été Z_1 A a","C"]}}"#);
            assert_eq!(
                analyze(&node, path, &body),
                (200, tokens(&expected)),
                "{name} {path}"
            );
            let detail = format!(r#"{{"analyzer":"{name}","text":"A","explain":true}}"#);
            let answer = analyze(&node, path, &detail);
            let expected = if gap == 0 && name == "fingerprint" {
                "org.opensearch.analysis.common.FingerprintAnalyzer"
            } else {
                name
            };
            assert!(
                answer.1.contains(&format!(r#""name":"{expected}""#)),
                "{}",
                answer.1
            );
        }
    }
    for n in [255, 256] {
        let text = format!("a {}", "b".repeat(n - 2));
        let body = format!(r#"{{"analyzer":"fingerprint","text":"{text}"}}"#);
        let expected = if n == 255 {
            tokens(&[tok(&text, 0, 255, "fingerprint", 0)])
        } else {
            tokens(&[])
        };
        assert_eq!(analyze(&node, "/_analyze", &body), (200, expected));
    }
    assert_eq!(counts(&node.store), before);
}
