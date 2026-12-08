//! docs/specs/ingest-split-join-json-fail: the `split`, `join`, `json` and
//! `fail` processors, as `ingest-common` runs them.

use oss_coordinator::ingest::Pipeline;

fn one(processor: &str, source: &str) -> Result<String, String> {
    let p = Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes())
        .expect("compiles");
    p.run(source.as_bytes())
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn refused(processor: &str) -> String {
    Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes()).expect_err("refused")
}

// AC-1
#[test]
fn split_cuts_a_string_on_a_regex_and_drops_trailing_empties_unless_asked() {
    let split = |extra: &str| format!(r#"{{"split":{{"field":"s","separator":"[,;]"{extra}}}}}"#);
    assert_eq!(
        one(&split(""), r#"{"s":"a,b;c,,"}"#).unwrap(),
        r#"{"s":["a","b","c"]}"#
    );
    assert_eq!(
        one(&split(r#","preserve_trailing":true"#), r#"{"s":"a,b,,"}"#).unwrap(),
        r#"{"s":["a","b","",""]}"#
    );
    assert_eq!(
        one(&split(r#","target_field":"t""#), r#"{"s":",a"}"#).unwrap(),
        r#"{"s":",a","t":["","a"]}"#,
        "a leading empty string stays"
    );
    assert_eq!(
        one(&split(""), r#"{"s":"abc"}"#).unwrap(),
        r#"{"s":["abc"]}"#,
        "no match: the string"
    );
    assert_eq!(one(&split(""), r#"{"s":""}"#).unwrap(), r#"{"s":[""]}"#);
}

// AC-2
#[test]
fn split_reports_a_missing_or_non_string_field_as_stock_does() {
    let split = r#"{"split":{"field":"s","separator":","}}"#;
    assert_eq!(
        one(split, "{}").unwrap_err(),
        "field [s] not present as part of path [s]"
    );
    assert_eq!(
        one(split, r#"{"s":5}"#).unwrap_err(),
        "field [s] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    let ignore = r#"{"split":{"field":"s","separator":",","ignore_missing":true}}"#;
    assert_eq!(one(ignore, "{}").unwrap(), "{}");
    assert_eq!(
        one(
            r#"{"split":{"field":"s","separator":","}}"#,
            r#"{"s":null}"#
        )
        .unwrap_err(),
        "field [s] is null, cannot split."
    );
}

// AC-1b
#[test]
fn split_edge_cases_follow_java() {
    let split = |extra: &str| format!(r#"{{"split":{{"field":"s","separator":","{extra}}}}}"#);
    assert_eq!(one(&split(""), r#"{"s":","}"#).unwrap(), r#"{"s":[]}"#);
    assert_eq!(
        one(&split(r#","preserve_trailing":true"#), r#"{"s":","}"#).unwrap(),
        r#"{"s":["",""]}"#
    );
    assert_eq!(
        one(&split(r#","ignore_missing":true"#), r#"{"s":null}"#).unwrap(),
        r#"{"s":null}"#
    );
    // A pattern that splits into over 65,536 pieces fails the document.
    let long = format!(r#"{{"s":"{}"}}"#, ",".repeat(70_000));
    assert!(one(&split(""), &long).unwrap_err().contains("pieces"));
}

// AC-3
#[test]
fn a_separator_that_can_match_nothing_or_is_not_a_regex_is_refused_at_compile() {
    assert!(refused(r#"{"split":{"field":"s","separator":"x*"}}"#).contains("[separator]"));
    assert!(refused(r#"{"split":{"field":"s","separator":"("}}"#).contains("[separator]"));
    for pattern in [r"(?i)a", r"\\bx", r"\\vx", r"a{1000}{1000}{1000}"] {
        let p = format!(
            r#"{{"split":{{"field":"s","separator":"{}"}}}}"#,
            pattern.replace('\\', "\\\\")
        );
        assert!(refused(&p).contains("[separator]"), "{pattern}");
    }
    assert!(
        refused(&format!(
            r#"{{"split":{{"field":"s","separator":"{}"}}}}"#,
            "a".repeat(5000)
        ))
        .contains("[separator]")
    );
    assert!(refused(r#"{"split":{"field":"s"}}"#).contains("[separator] required property"));
}

// AC-4
#[test]
fn join_writes_a_list_as_one_string() {
    let join = r#"{"join":{"field":"l","separator":"-"}}"#;
    assert_eq!(
        one(join, r#"{"l":["a",1,true,2.5]}"#).unwrap(),
        r#"{"l":"a-1-true-2.5"}"#
    );
    assert_eq!(
        one(
            r#"{"join":{"field":"l","separator":",","target_field":"j"}}"#,
            r#"{"l":[]}"#
        )
        .unwrap(),
        r#"{"l":[],"j":""}"#
    );
    assert_eq!(
        one(join, r#"{"l":"x"}"#).unwrap_err(),
        "field [l] of type [java.lang.String] cannot be cast to [java.util.List]"
    );
    assert_eq!(
        one(join, r#"{"l":null}"#).unwrap_err(),
        "field [l] is null, cannot join."
    );
    assert_eq!(
        one(join, r#"{"l":[{"a":1},[2,3]]}"#).unwrap(),
        r#"{"l":"{a=1}-[2, 3]"}"#,
        "Java's toString of a map and a list"
    );
    assert_eq!(
        one(join, r#"{"l":[1.50,1e3]}"#).unwrap(),
        r#"{"l":"1.5-1000.0"}"#,
        "numbers as Java prints them"
    );
    assert_eq!(
        one(
            r#"{"join":{"field":"l","separator":""}}"#,
            r#"{"l":["a","b"]}"#
        )
        .unwrap(),
        r#"{"l":"ab"}"#,
        "an empty separator is allowed"
    );
    assert!(
        one(join, r#"{"l":["a",null]}"#)
            .unwrap_err()
            .contains("null")
    );
    let wide = format!(
        r#"{{"join":{{"field":"l","separator":"{}"}}}}"#,
        "x".repeat(4000)
    );
    let list = format!(r#"{{"l":[{}]}}"#, vec!["1"; 3000].join(","));
    assert!(one(&wide, &list).unwrap_err().contains("joins to over"));
}

// AC-5
#[test]
fn json_parses_a_string_into_a_value_or_into_the_root() {
    let json = r#"{"json":{"field":"j","target_field":"t"}}"#;
    assert_eq!(
        one(json, r#"{"j":"{\"a\":[1,2]}"}"#).unwrap(),
        r#"{"j":"{\"a\":[1,2]}","t":{"a":[1,2]}}"#
    );
    assert_eq!(one(json, r#"{"j":"7"}"#).unwrap(), r#"{"j":"7","t":7}"#);
    let root = r#"{"json":{"field":"j","add_to_root":true}}"#;
    assert_eq!(
        one(root, r#"{"j":"{\"a\":1}","a":0}"#).unwrap(),
        r#"{"j":"{\"a\":1}","a":1}"#
    );
    assert_eq!(
        one(root, r#"{"j":"[1]"}"#).unwrap_err(),
        "cannot add non-map fields to root of document"
    );
    assert!(
        one(json, r#"{"j":"{"}"#).is_err(),
        "bad JSON fails the document"
    );
    assert!(
        refused(r#"{"json":{"field":"j","add_to_root":true,"target_field":"t"}}"#)
            .contains("add_to_root")
    );
}

// AC-6
#[test]
fn fail_stops_the_document_with_its_message_unless_handled() {
    assert_eq!(
        one(r#"{"fail":{"message":"no good"}}"#, "{}").unwrap_err(),
        "no good"
    );
    assert_eq!(
        one(
            r#"{"fail":{"message":"no good","ignore_failure":true}}"#,
            r#"{"a":1}"#
        )
        .unwrap(),
        r#"{"a":1}"#
    );
    assert_eq!(one(r#"{"fail":{"message":""}}"#, "{}").unwrap_err(), "");
    let handled = r#"{"processors":[{"fail":{"message":"x","on_failure":[{"set":{"field":"h","value":1}}]}}]}"#;
    let p = Pipeline::compile(handled.as_bytes()).expect("compiles");
    assert_eq!(
        String::from_utf8(p.run(b"{}").expect("handled")).expect("utf8"),
        r#"{"h":1}"#
    );
    assert!(refused(r#"{"fail":{}}"#).contains("[message] required property"));
    assert!(refused(r#"{"fail":{"message":"{{x}}"}}"#).contains("templates"));
    assert!(
        refused(&format!(
            r#"{{"fail":{{"message":"{}"}}}}"#,
            "m".repeat(5000)
        ))
        .contains("over")
    );
}
