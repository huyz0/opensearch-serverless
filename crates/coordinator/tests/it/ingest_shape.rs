//! docs/specs/ingest-copy-sort-bytes: the `copy`, `sort` and `bytes` processors.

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

fn copy(extra: &str) -> String {
    format!(r#"{{"copy":{{"source_field":"a","target_field":"b"{extra}}}}}"#)
}

fn sort(extra: &str) -> String {
    format!(r#"{{"sort":{{"field":"a"{extra}}}}}"#)
}

fn bytes(source: &str) -> Result<String, String> {
    one(
        r#"{"bytes":{"field":"a","target_field":"n"}}"#,
        &format!(r#"{{"a":{source}}}"#),
    )
}

// AC-1
#[test]
fn copy_copies_deeply_and_fails_as_java_does() {
    assert_eq!(
        one(&copy(""), r#"{"a":{"x":[1,2]}}"#).unwrap(),
        r#"{"a":{"x":[1,2]},"b":{"x":[1,2]}}"#
    );
    assert_eq!(
        one(&copy(r#","remove_source":true"#), r#"{"a":1}"#).unwrap(),
        r#"{"b":1}"#
    );
    assert_eq!(
        one(&copy(""), r#"{"c":1}"#).unwrap_err(),
        "source field [a] doesn't exist"
    );
    assert_eq!(
        one(&copy(r#","ignore_missing":true"#), r#"{"c":1}"#).unwrap(),
        r#"{"c":1}"#
    );
    assert_eq!(
        one(&copy(""), r#"{"a":1,"b":2}"#).unwrap_err(),
        "target field [b] already exists"
    );
    assert_eq!(
        one(&copy(r#","override_target":true"#), r#"{"a":1,"b":2}"#).unwrap(),
        r#"{"a":1,"b":1}"#
    );
    // A null target is replaced without `override_target`.
    assert_eq!(
        one(&copy(""), r#"{"a":1,"b":null}"#).unwrap(),
        r#"{"a":1,"b":1}"#
    );
    assert_eq!(
        one(
            r#"{"copy":{"source_field":"a","target_field":"a"}}"#,
            r#"{"a":1}"#
        )
        .unwrap_err(),
        "source field path and target field path cannot be same"
    );
    // A null source is copied.
    assert_eq!(
        one(&copy(""), r#"{"a":null}"#).unwrap(),
        r#"{"a":null,"b":null}"#
    );
}

// AC-2
#[test]
fn copy_refuses_a_template_path() {
    assert!(
        refused(r#"{"copy":{"source_field":"{{a}}","target_field":"b"}}"#).contains("templates")
    );
    assert!(
        refused(r#"{"copy":{"source_field":"a","target_field":"{{b}}"}}"#).contains("templates")
    );
    assert!(refused(r#"{"copy":{"source_field":"a"}}"#).contains("[target_field]"));
    assert!(refused(r#"{"copy":{"target_field":"a"}}"#).contains("[source_field]"));
}

// AC-3
#[test]
fn sort_orders_each_kind_both_ways() {
    let desc = sort(r#","order":"desc""#);
    for (list, asc, down) in [
        (r#"["b","a","c"]"#, r#"["a","b","c"]"#, r#"["c","b","a"]"#),
        (r#"[3,1,2]"#, r#"[1,2,3]"#, r#"[3,2,1]"#),
        (
            r#"[2.5,-1.5,0.5]"#,
            r#"[-1.5,0.5,2.5]"#,
            r#"[2.5,0.5,-1.5]"#,
        ),
        (r#"[true,false]"#, r#"[false,true]"#, r#"[true,false]"#),
        (
            r#"[10000000000,5]"#.replace("5]", "5000000000]").as_str(),
            r#"[5000000000,10000000000]"#,
            r#"[10000000000,5000000000]"#,
        ),
        (r#"[]"#, r#"[]"#, r#"[]"#),
        (r#"[{"k":1}]"#, r#"[{"k":1}]"#, r#"[{"k":1}]"#),
    ] {
        let source = format!(r#"{{"a":{list}}}"#);
        assert_eq!(
            one(&sort(""), &source).unwrap(),
            format!(r#"{{"a":{asc}}}"#)
        );
        assert_eq!(one(&desc, &source).unwrap(), format!(r#"{{"a":{down}}}"#));
    }
    // UTF-16 order: U+FF5E (one unit) sorts after U+1F600 (a surrogate pair).
    assert_eq!(
        one(&sort(""), "{\"a\":[\"\u{ff5e}\",\"\u{1f600}\"]}").unwrap(),
        "{\"a\":[\"\u{1f600}\",\"\u{ff5e}\"]}"
    );
    assert_eq!(
        one(
            r#"{"sort":{"field":"a","target_field":"s"}}"#,
            r#"{"a":[2,1]}"#
        )
        .unwrap(),
        r#"{"a":[2,1],"s":[1,2]}"#
    );
    assert_eq!(
        one(&sort(r#","order":"asc""#), r#"{"a":[2,1]}"#).unwrap(),
        r#"{"a":[1,2]}"#
    );
    let refusal = refused(&sort(r#","order":"up""#));
    assert!(
        refusal.contains("Sort direction [up] not recognized"),
        "{refusal}"
    );
    assert!(refused(&sort(r#","order":1"#)).contains("[order]"));
}

// AC-4
#[test]
fn sort_fails_what_java_cannot_compare() {
    assert_eq!(
        one(&sort(""), r#"{"c":1}"#).unwrap_err(),
        "field [a] not present as part of path [a]"
    );
    assert_eq!(
        one(&sort(""), r#"{"a":null}"#).unwrap_err(),
        "field [a] is null, cannot sort."
    );
    assert_eq!(
        one(&sort(""), r#"{"a":"x"}"#).unwrap_err(),
        "field [a] of type [java.lang.String] cannot be cast to [java.util.List]"
    );
    for list in [
        r#"[1,"a"]"#,
        r#"[1,2.5]"#,
        r#"[1,3000000000]"#,
        r#"[null,1]"#,
        r#"[[1],[2]]"#,
        r#"[1,true]"#,
        r#"[99999999999999999999,1]"#,
    ] {
        let source = format!(r#"{{"a":{list}}}"#);
        assert!(one(&sort(""), &source).is_err(), "{list}");
    }
}

// AC-5
#[test]
fn bytes_reads_every_unit() {
    for (text, n) in [
        ("1b", "1"),
        ("1kb", "1024"),
        ("1k", "1024"),
        ("2MB", "2097152"),
        ("2m", "2097152"),
        ("3gb", "3221225472"),
        ("1g", "1073741824"),
        ("1tb", "1099511627776"),
        ("1t", "1099511627776"),
        ("1pb", "1125899906842624"),
        ("1p", "1125899906842624"),
        (" 5 kb ", "5120"),
        ("0", "0"),
        ("-1", "-1"),
        ("+3kb", "3072"),
        ("-1kb", "-1024"),
        ("-1b", "-1"),
        ("0b", "0"),
        ("9007199254740991kb", "9223372036854774784"),
    ] {
        assert_eq!(
            bytes(&format!("\"{text}\"")).unwrap(),
            format!(r#"{{"a":"{text}","n":{n}}}"#),
            "{text}"
        );
    }
    assert_eq!(
        one(r#"{"bytes":{"field":"a"}}"#, r#"{"a":["1kb","2b"]}"#).unwrap(),
        r#"{"a":[1024,2]}"#
    );
}

// AC-6
#[test]
fn bytes_fails_as_byte_size_value_does() {
    let set = "failed to parse setting [Ingest Field] with value";
    for (text, message) in [
        ("1.5kb", "Failed to parse bytes value [1.5kb]. Fractional bytes values have been deprecated since Legacy 6.2. Use non-fractional bytes values instead: found for setting [Ingest Field]".to_owned()),
        ("xkb", "failed to parse [xkb]".to_owned()),
        ("10", format!("{set} [10] as a size in bytes: unit is missing or unrecognized")),
        ("-5kb", format!("{set} [-5kb] as a size in bytes")),
        ("9999999999999pb", format!("{set} [9999999999999pb] as a size in bytes")),
        ("9007199254740992kb", format!("{set} [9007199254740992kb] as a size in bytes")),
        ("xb", "For input string: \"x\"".to_owned()),
        ("-5b", "Values less than -1 bytes are not supported: -5b".to_owned()),
    ] {
        assert_eq!(bytes(&format!("\"{text}\"")).unwrap_err(), message, "{text}");
    }
    assert_eq!(
        bytes("5").unwrap_err(),
        "field [a] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    assert_eq!(
        bytes("null").unwrap_err(),
        "field [a] is null, cannot process it."
    );
    assert_eq!(
        one(r#"{"bytes":{"field":"a"}}"#, r#"{"a":["1kb",2]}"#).unwrap_err(),
        "value [2] of type [java.lang.Integer] in list field [a] cannot be cast to [java.lang.String]"
    );
    let ignore = r#"{"bytes":{"field":"a","ignore_missing":true}}"#;
    assert_eq!(one(ignore, r#"{"c":1}"#).unwrap(), r#"{"c":1}"#);
    assert_eq!(one(ignore, r#"{"a":null}"#).unwrap(), r#"{"a":null}"#);
    assert_eq!(
        one(r#"{"bytes":{"field":"a"}}"#, r#"{"c":1}"#).unwrap_err(),
        "field [a] not present as part of path [a]"
    );
}
