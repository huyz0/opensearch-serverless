//! docs/specs/ingest-gsub-urldecode: the `gsub` and `urldecode` processors.

use oss_coordinator::ingest::{PROCESSORS, Pipeline};

fn one(processor: &str, source: &str) -> Result<String, String> {
    let p = Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes())
        .expect("compiles");
    p.run(source.as_bytes())
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn refused(processor: &str) -> String {
    Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes()).expect_err("refused")
}

fn gsub(pattern: &str, replacement: &str, extra: &str) -> String {
    format!(
        r#"{{"gsub":{{"field":"s","pattern":"{pattern}","replacement":"{replacement}"{extra}}}}}"#
    )
}

// AC-1
#[test]
fn gsub_replaces_every_match_and_reads_groups_as_java_does() {
    assert_eq!(
        one(&gsub("[0-9]+", "#", ""), r#"{"s":"a1b22c"}"#).unwrap(),
        r#"{"s":"a#b#c"}"#
    );
    assert_eq!(
        one(&gsub("(a)(b)?", "[$1$2]", ""), r#"{"s":"ab a"}"#).unwrap(),
        r#"{"s":"[ab] [a]"}"#,
        "an unmatched group is empty"
    );
    // One group: `$12` is group 1 then the character 2.
    assert_eq!(
        one(&gsub("(x)", "$12", ""), r#"{"s":"x"}"#).unwrap(),
        r#"{"s":"x2"}"#
    );
    assert_eq!(
        one(&gsub("x", "\\\\$", ""), r#"{"s":"axb"}"#).unwrap(),
        r#"{"s":"a$b"}"#,
        "a backslash escapes the next character"
    );
    assert_eq!(
        one(&gsub("o", "0", r#","target_field":"t""#), r#"{"s":"foo"}"#).unwrap(),
        r#"{"s":"foo","t":"f00"}"#
    );
    assert_eq!(
        one(&gsub("o", "0", r#","ignore_missing":true"#), r#"{"n":1}"#).unwrap(),
        r#"{"n":1}"#
    );
    assert_eq!(
        one(&gsub("o", "0", ""), r#"{"n":1}"#).unwrap_err(),
        "field [s] not present as part of path [s]"
    );
}

// AC-2
#[test]
fn a_replacement_fault_is_raised_when_a_match_is_replaced() {
    for (replacement, message) in [
        ("$", "Illegal group reference"),
        ("$a", "Illegal group reference"),
        ("$2", "No group 2"),
        ("x\\\\", "character to be escaped is missing"),
        ("${n}", "No group with name {n}"),
    ] {
        let p = gsub("(x)", replacement, "");
        assert_eq!(
            one(&p, r#"{"s":"x"}"#).unwrap_err(),
            message,
            "{replacement}"
        );
        assert_eq!(
            one(&p, r#"{"s":"none"}"#).unwrap(),
            r#"{"s":"none"}"#,
            "{replacement}: no match, no fault"
        );
    }
}

// AC-2
#[test]
fn a_named_reference_stops_at_a_non_alphanumeric_and_numbers_follow_the_groups() {
    let p = gsub("(x)", "${a-b}", "");
    assert_eq!(
        one(&p, r#"{"s":"x"}"#).unwrap_err(),
        "named capturing group is missing trailing '}'"
    );
    // Eleven groups: `$11` is group 11, not group 1 then `1`.
    let p = gsub("(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)", "$11", "");
    assert_eq!(one(&p, r#"{"s":"abcdefghijk"}"#).unwrap(), r#"{"s":"k"}"#);
}

// AC-2
#[test]
fn the_replaced_text_is_cut_off_just_past_eight_mebibytes() {
    let fill = "b".repeat(4096);
    let p = gsub("a", &fill, "");
    let at = format!(r#"{{"s":"{}"}}"#, "a".repeat(2048));
    assert_eq!(one(&p, &at).unwrap().len(), (8 << 20) + 8);
    let over = format!(r#"{{"s":"{}"}}"#, "a".repeat(2049));
    assert!(one(&p, &over).unwrap_err().contains("over"));
}

// AC-3
#[test]
fn gsub_refuses_a_pattern_java_would_run_differently() {
    for pattern in ["a*", "^", "(?i)a", "(?<n>a)", "\\\\bw", "(", "x|"] {
        let refusal = refused(&gsub(pattern, "-", ""));
        assert!(refusal.contains("[pattern]"), "{pattern}: {refusal}");
    }
    assert!(refused(r#"{"gsub":{"field":"s","pattern":"a"}}"#).contains("[replacement]"));
    assert!(refused(r#"{"gsub":{"field":"s","replacement":"a"}}"#).contains("[pattern]"));
    let long = "a".repeat(5000);
    assert!(refused(&gsub(&long, "-", "")).contains("at most"));
}

// AC-3
#[test]
fn the_pattern_and_replacement_bounds_are_exact_and_independent() {
    let at = "a".repeat(4096);
    let over = "a".repeat(4097);
    for (pattern, replacement, ok) in [
        (&at[..], "-", true),
        (&over[..], "-", false),
        ("a", &at[..], true),
        ("a", &over[..], false),
    ] {
        let body = format!(r#"{{"processors":[{}]}}"#, gsub(pattern, replacement, ""));
        assert_eq!(Pipeline::compile(body.as_bytes()).is_ok(), ok);
    }
}

// AC-4
#[test]
fn urldecode_decodes_plus_percent_and_utf8() {
    let url = r#"{"urldecode":{"field":"s"}}"#;
    assert_eq!(
        one(url, r#"{"s":"a+b%20c%C3%A9%2B"}"#).unwrap(),
        r#"{"s":"a b cé+"}"#
    );
    assert_eq!(
        one(url, r#"{"s":"%FF"}"#).unwrap(),
        "{\"s\":\"\u{fffd}\"}",
        "bad UTF-8 becomes the replacement character"
    );
    assert!(
        one(url, r#"{"s":"%zz"}"#)
            .unwrap_err()
            .starts_with("URLDecoder: Illegal hex characters in escape (%) pattern")
    );
    assert!(
        one(url, r#"{"s":"100%"}"#)
            .unwrap_err()
            .starts_with("URLDecoder: Incomplete trailing escape (%) pattern")
    );
    assert!(
        one(url, r#"{"s":"%4"}"#)
            .unwrap_err()
            .starts_with("URLDecoder: Incomplete trailing escape (%) pattern")
    );
}

// AC-5
#[test]
fn both_fail_a_missing_or_non_string_field_and_are_listed() {
    for name in ["gsub", "urldecode"] {
        assert!(PROCESSORS.contains(&name), "{name}");
    }
    let url = r#"{"urldecode":{"field":"s"}}"#;
    assert_eq!(
        one(url, r#"{"n":1}"#).unwrap_err(),
        "field [s] not present as part of path [s]"
    );
    assert_eq!(
        one(url, r#"{"s":5}"#).unwrap_err(),
        "field [s] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    assert_eq!(
        one(
            r#"{"urldecode":{"field":"n","ignore_missing":true}}"#,
            r#"{"s":"%41"}"#
        )
        .unwrap(),
        r#"{"s":"%41"}"#
    );
}
