//! docs/specs/ingest-csv: the `csv` processor.

use oss_coordinator::ingest::Pipeline;

fn run(processor: &str, source: &str) -> Result<String, String> {
    let p = Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes())
        .expect("compiles");
    p.run(source.as_bytes())
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn refused(processor: &str) -> String {
    Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes()).expect_err("refused")
}

/// A `csv` over field `m` into `a` `b` `c` `d` (and the extra options).
fn csv(extra: &str) -> String {
    format!(r#"{{"csv":{{"field":"m","target_fields":["a","b","c","d"]{extra}}}}}"#)
}

/// The document `line` leaves behind, without the source field.
fn parsed(extra: &str, line: &str) -> Result<String, String> {
    let source = format!(r#"{{"m":"{line}"}}"#);
    run(&csv(extra), &source).map(|out| out.replacen(&format!(r#""m":"{line}""#), "", 1))
}

// AC-1
#[test]
fn fields_are_cut_quoted_and_unescaped() {
    assert_eq!(
        parsed("", "x,y,z").unwrap(),
        r#"{,"a":"x","b":"y","c":"z"}"#
    );
    assert_eq!(
        parsed("", r#"\"x,y\",\"p\nq\",r"#).unwrap(),
        r#"{,"a":"x,y","b":"p\nq","c":"r"}"#
    );
    assert_eq!(
        parsed("", r#"\"a\"\"b\",c"#).unwrap(),
        r#"{,"a":"a\"b","b":"c"}"#
    );
    assert_eq!(parsed("", r#"\"\"\"x\"\"\""#).unwrap(), r#"{,"a":"\"x\""}"#);
    // Fewer fields than headers leave the rest out; more stop at the last header.
    assert_eq!(parsed("", "x,y").unwrap(), r#"{,"a":"x","b":"y"}"#);
    assert_eq!(
        parsed("", "1,2,3,4,5,6").unwrap(),
        r#"{,"a":"1","b":"2","c":"3","d":"4"}"#
    );
    assert_eq!(parsed("", "").unwrap(), "{}");
    assert_eq!(parsed("", r#"\"a\""#).unwrap(), r#"{,"a":"a"}"#);
    assert_eq!(parsed("", r#"\"\""#).unwrap(), "{}");
    // Whitespace after a quoted field is dropped; one before it too.
    assert_eq!(parsed("", r#"\"x\" ,y"#).unwrap(), r#"{,"a":"x","b":"y"}"#);
    assert_eq!(
        parsed("", r#"  \"x\"  ,y"#).unwrap(),
        r#"{,"a":"x","b":"y"}"#
    );
    assert_eq!(parsed("", r#"\"x\"  "#).unwrap(), r#"{,"a":"x"}"#);
    // A header may name a nested path.
    assert_eq!(
        run(
            r#"{"csv":{"field":"m","target_fields":["o.p"]}}"#,
            r#"{"m":"v"}"#
        )
        .unwrap(),
        r#"{"m":"v","o":{"p":"v"}}"#
    );
}

// AC-2
#[test]
fn empty_fields_are_skipped_or_filled() {
    assert_eq!(parsed("", ",,x,,y").unwrap(), r#"{,"c":"x"}"#);
    assert_eq!(parsed("", "x,,y").unwrap(), r#"{,"a":"x","c":"y"}"#);
    assert_eq!(
        parsed(r#","empty_value":"-""#, "x,,y,").unwrap(),
        r#"{,"a":"x","b":"-","c":"y"}"#
    );
    assert_eq!(
        parsed(r#","empty_value":0"#, ",x").unwrap(),
        r#"{,"a":0,"b":"x"}"#
    );
    assert_eq!(
        parsed(r#","empty_value":"""#, ",x").unwrap(),
        r#"{,"a":"","b":"x"}"#
    );
    assert_eq!(
        parsed(r#","empty_value":{"k":[1]}"#, ",x").unwrap(),
        r#"{,"a":{"k":[1]},"b":"x"}"#
    );
}

// AC-3
#[test]
fn trim_and_custom_quote_and_separator_read_as_java_does() {
    let line = r#"  abc   , def,ghi  , \"  ooo  \""#;
    assert_eq!(
        parsed(r#","trim":true"#, line).unwrap(),
        r#"{,"a":"abc","b":"def","c":"ghi","d":"  ooo  "}"#
    );
    // Untrimmed: the whitespace stays in a bare field, and goes around a quoted one.
    let untrimmed = r#"  abc   , def,ghi  ,   \"ooo\"    ,  \"jjj\"   "#;
    assert_eq!(
        parsed("", untrimmed).unwrap(),
        r#"{,"a":"  abc   ","b":" def","c":"ghi  ","d":"ooo"}"#
    );
    assert_eq!(
        parsed(r#","separator":";","quote":"'""#, "'x;y';z").unwrap(),
        r#"{,"a":"x;y","b":"z"}"#
    );
    assert_eq!(
        parsed(r#","separator":"\t""#, "x\\ty").unwrap(),
        r#"{,"a":"x","b":"y"}"#
    );
}

// AC-4
#[test]
fn a_malformed_line_fails_with_javas_message_and_index() {
    for (line, message) in [
        ("abc\\\"abc", "Illegal character inside unquoted field at 3"),
        ("\\\"abc\\\"asd", "character 'a' after quoted field at 5"),
        ("\\\"abcasd", "Unmatched quote"),
        ("abc\\nabc", "Illegal character inside unquoted field at 3"),
        ("abc\\rabc", "Illegal character inside unquoted field at 3"),
        ("x,\\\"y\\\"z", "character 'z' after quoted field at 5"),
        // A supplementary character is two UTF-16 units.
        (
            "\u{1f600}\u{1f600}\\\"",
            "Illegal character inside unquoted field at 4",
        ),
    ] {
        assert_eq!(parsed("", line).unwrap_err(), message, "{line}");
    }
}

// AC-5
#[test]
fn a_missing_null_or_non_string_field_fails_as_java_does() {
    assert_eq!(
        run(&csv(""), r#"{"x":1}"#).unwrap_err(),
        "field [m] not present as part of path [m]"
    );
    let ignore = csv(r#","ignore_missing":true"#);
    assert_eq!(run(&ignore, r#"{"x":1}"#).unwrap(), r#"{"x":1}"#);
    assert_eq!(run(&ignore, r#"{"m":null}"#).unwrap(), r#"{"m":null}"#);
    assert_eq!(
        run(&csv(""), r#"{"m":null}"#).unwrap_err(),
        "field [m] is null, cannot process it."
    );
    assert_eq!(
        run(&csv(""), r#"{"m":5}"#).unwrap_err(),
        "field [m] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
}

// AC-6
#[test]
fn a_definition_java_refuses_or_this_node_cannot_run_is_refused() {
    for (config, word) in [
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"quote":"ab"}}"#,
            "[quote] quote has to be single character like \" or '",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"quote":""}}"#,
            "[quote] quote has to be single character",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"quote":"😀"}}"#,
            "[quote]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"quote":1}}"#,
            "[quote]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"separator":";;"}}"#,
            "[separator] separator has to be single character like , or ;",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"separator":""}}"#,
            "[separator] separator has to be single character",
        ),
        (
            r#"{"csv":{"field":"m"}}"#,
            "[target_fields] required property is missing",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":[]}}"#,
            "[target_fields] target fields list can't be empty",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":"a"}}"#,
            "[target_fields]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":[""]}}"#,
            "[target_fields]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":[1]}}"#,
            "[target_fields]",
        ),
        (r#"{"csv":{"target_fields":["a"]}}"#, "[field]"),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"empty_value":null}}"#,
            "[empty_value]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"trim":"yes"}}"#,
            "[trim]",
        ),
        (
            r#"{"csv":{"field":"m","target_fields":["a"],"other":1}}"#,
            "does not support the option [other]",
        ),
    ] {
        let refusal = refused(config);
        assert!(refusal.contains(word), "{config}: {refusal}");
    }
    let headers = |n: usize| {
        let list: Vec<String> = (0..n).map(|i| format!("\"h{i}\"")).collect();
        let body = format!(
            r#"{{"processors":[{{"csv":{{"field":"m","target_fields":[{}]}}}}]}}"#,
            list.join(",")
        );
        Pipeline::compile(body.as_bytes()).is_ok()
    };
    assert!(headers(4096));
    assert!(!headers(4097));
}
