//! docs/specs/ingest-kv: the `kv` processor.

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

fn kv(extra: &str) -> String {
    format!(r#"{{"kv":{{"field":"m","field_split":"&","value_split":"="{extra}}}}}"#)
}

// AC-1
#[test]
fn pairs_become_fields_and_a_repeated_key_becomes_a_list() {
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1&b=2"}"#).unwrap(),
        r#"{"m":"a=1&b=2","a":"1","b":"2"}"#
    );
    // Only the first value_split cuts.
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1=2"}"#).unwrap(),
        r#"{"m":"a=1=2","a":"1=2"}"#
    );
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1&a=2&a=3"}"#).unwrap(),
        r#"{"m":"a=1&a=2&a=3","a":["1","2","3"]}"#
    );
    // A field that is there becomes a list with the new value after it.
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1","a":"x"}"#).unwrap(),
        r#"{"m":"a=1","a":["x","1"]}"#
    );
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1","a":["x"]}"#).unwrap(),
        r#"{"m":"a=1","a":["x","1"]}"#
    );
    assert_eq!(
        run(&kv(""), r#"{"m":"a=1","a":null}"#).unwrap(),
        r#"{"m":"a=1","a":[null,"1"]}"#
    );
    // A dotted key makes an object.
    assert_eq!(
        run(&kv(""), r#"{"m":"a.b=1"}"#).unwrap(),
        r#"{"m":"a.b=1","a":{"b":"1"}}"#
    );
    // A trailing separator and a trailing empty value are fine.
    assert_eq!(
        run(&kv(""), r#"{"m":"a=&b=2&"}"#).unwrap(),
        r#"{"m":"a=&b=2&","a":"","b":"2"}"#
    );
    // Patterns split too.
    assert_eq!(
        run(
            r#"{"kv":{"field":"m","field_split":"\\s*;\\s*","value_split":":\\s*"}}"#,
            r#"{"m":"a:1 ;  b:   2"}"#
        )
        .unwrap(),
        r#"{"m":"a:1 ;  b:   2","a":"1","b":"2"}"#
    );
}

// AC-2
#[test]
fn target_prefix_include_and_exclude_shape_the_keys() {
    assert_eq!(
        run(
            &kv(r#","target_field":"t","prefix":"p_""#),
            r#"{"m":"a=1"}"#
        )
        .unwrap(),
        r#"{"m":"a=1","t":{"p_a":"1"}}"#
    );
    assert_eq!(
        run(&kv(r#","prefix":"p_""#), r#"{"m":"a=1"}"#).unwrap(),
        r#"{"m":"a=1","p_a":"1"}"#
    );
    assert_eq!(
        run(&kv(r#","target_field":"""#), r#"{"m":"a=1"}"#).unwrap(),
        r#"{"m":"a=1","a":"1"}"#
    );
    let source = r#"{"m":"a=1&b=2&c=3"}"#;
    assert_eq!(
        run(&kv(r#","include_keys":["a","c"]"#), source).unwrap(),
        r#"{"m":"a=1&b=2&c=3","a":"1","c":"3"}"#
    );
    assert_eq!(
        run(&kv(r#","exclude_keys":["a"]"#), source).unwrap(),
        r#"{"m":"a=1&b=2&c=3","b":"2","c":"3"}"#
    );
    assert_eq!(
        run(
            &kv(r#","include_keys":["a","b"],"exclude_keys":["a"]"#),
            source
        )
        .unwrap(),
        r#"{"m":"a=1&b=2&c=3","b":"2"}"#
    );
}

// AC-3
#[test]
fn trim_and_brackets_read_as_java_regex_replacement_does() {
    assert_eq!(
        run(
            &kv(r#","trim_key":" ","trim_value":" ""#),
            r#"{"m":" a = 1 &  b=2 "}"#
        )
        .unwrap(),
        r#"{"m":" a = 1 &  b=2 ","a":"1","b":"2"}"#
    );
    assert_eq!(
        run(&kv(r#","trim_value":"\"'""#), r#"{"m":"a=\"x'"}"#).unwrap(),
        r#"{"m":"a=\"x'","a":"x"}"#
    );
    for (value, want) in [
        ("(1)", "1"),
        ("[1]", "1"),
        ("<1>", "1"),
        ("\\\"1\\\"", "1"),
        ("'1'", "1"),
        ("(1", "1"),
        ("1)", "1"),
        ("(1]", "1"),
        ("1(", "1("),
        (")1", ")1"),
        ("((1))", "(1)"),
        ("\\\"", ""),
        ("()", ""),
        ("", ""),
    ] {
        let source = format!(r#"{{"m":"a={value}"}}"#);
        let out = run(&kv(r#","strip_brackets":true"#), &source).unwrap();
        assert_eq!(
            out,
            format!(r#"{{"m":"a={value}","a":"{want}"}}"#),
            "{value}"
        );
    }
    // Brackets go before the trim.
    assert_eq!(
        run(
            &kv(r#","strip_brackets":true,"trim_value":" ""#),
            r#"{"m":"a=( 1 )"}"#
        )
        .unwrap(),
        r#"{"m":"a=( 1 )","a":"1"}"#
    );
}

// AC-3
#[test]
fn a_final_line_terminator_stays_where_javas_dollar_stops() {
    // `$` matches before a final terminator, so the trailing run before it goes.
    assert_eq!(
        run(&kv(r#","trim_value":" ""#), r#"{"m":"a=1 \n"}"#).unwrap(),
        r#"{"m":"a=1 \n","a":"1\n"}"#
    );
    assert_eq!(
        run(&kv(r#","trim_value":" ""#), r#"{"m":"a=  \n"}"#).unwrap(),
        r#"{"m":"a=  \n","a":"\n"}"#
    );
    assert_eq!(
        run(&kv(r#","trim_value":" ""#), r#"{"m":"a=1 \r\n"}"#).unwrap(),
        r#"{"m":"a=1 \r\n","a":"1\r\n"}"#
    );
    assert_eq!(
        run(&kv(r#","strip_brackets":true"#), r#"{"m":"a=(1)\n"}"#).unwrap(),
        r#"{"m":"a=(1)\n","a":"1\n"}"#
    );
    // Only the final one counts.
    assert_eq!(
        run(&kv(r#","trim_value":" ""#), r#"{"m":"a=1 \n "}"#).unwrap(),
        r#"{"m":"a=1 \n ","a":"1 \n"}"#
    );
}

// AC-4
#[test]
fn a_missing_null_or_malformed_field_fails_as_java_does() {
    assert_eq!(
        run(&kv(""), r#"{"x":1}"#).unwrap_err(),
        "field [m] doesn't exist"
    );
    let ignore = kv(r#","ignore_missing":true"#);
    assert_eq!(run(&ignore, r#"{"x":1}"#).unwrap(), r#"{"x":1}"#);
    assert_eq!(run(&ignore, r#"{"m":null}"#).unwrap(), r#"{"m":null}"#);
    assert_eq!(
        run(&kv(""), r#"{"m":null}"#).unwrap_err(),
        "field [m] is null, cannot extract key-value pairs. "
    );
    assert_eq!(
        run(&kv(""), r#"{"m":5}"#).unwrap_err(),
        "field [m] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    for source in [
        r#"{"m":"a"}"#,
        r#"{"m":"a=1&&b=2"}"#,
        r#"{"m":"&a=1"}"#,
        r#"{"m":""}"#,
    ] {
        assert_eq!(
            run(&kv(""), source).unwrap_err(),
            "field [m] does not contain value_split [=]",
            "{source}"
        );
    }
}

// AC-5
#[test]
fn a_definition_this_node_would_run_differently_is_refused() {
    let with = |extra: &str| refused(&kv(extra));
    for (field_split, value_split, key) in [
        ("x*", "=", "field_split"),
        ("(?i)x", "=", "field_split"),
        ("&", "\\\\bx", "value_split"),
        ("&", "(", "value_split"),
    ] {
        let config = format!(
            r#"{{"kv":{{"field":"m","field_split":"{field_split}","value_split":"{value_split}"}}}}"#
        );
        let refusal = refused(&config);
        assert!(
            refusal.contains(&format!("[{key}]")),
            "{field_split} {value_split}: {refusal}"
        );
    }
    assert!(with(r#","trim_key":"""#).contains("[trim_key]"));
    assert!(with(r#","trim_value":"[a]""#).contains("[trim_value]"));
    assert!(with(r#","trim_value":"a-z""#).contains("[trim_value]"));
    assert!(with(r#","trim_key":"\n""#).contains("[trim_key]"));
    assert!(with(r#","trim_key":5"#).contains("[trim_key]"));
    assert!(with(r#","prefix":5"#).contains("[prefix]"));
    assert!(with(r#","include_keys":"a""#).contains("[include_keys]"));
    assert!(with(r#","exclude_keys":[1]"#).contains("[exclude_keys]"));
    assert!(
        refused(r#"{"kv":{"field":"m{{x}}","field_split":"&","value_split":"="}}"#)
            .contains("templates")
    );
    assert!(refused(r#"{"kv":{"field_split":"&","value_split":"="}}"#).contains("[field]"));
    assert!(refused(r#"{"kv":{"field":"m","value_split":"="}}"#).contains("[field_split]"));
    assert!(refused(r#"{"kv":{"field":"m","field_split":"&"}}"#).contains("[value_split]"));
}

// AC-5
#[test]
fn the_text_and_key_bounds_are_exact() {
    let at = "a".repeat(4096);
    let over = "a".repeat(4097);
    let split = |field_split: &str, value_split: &str, extra: &str| {
        let body = format!(
            r#"{{"processors":[{{"kv":{{"field":"m","field_split":"{field_split}","value_split":"{value_split}"{extra}}}}}]}}"#
        );
        Pipeline::compile(body.as_bytes()).is_ok()
    };
    assert!(split(&at, "=", ""));
    assert!(!split(&over, "=", ""));
    assert!(split("&", &at, ""));
    assert!(!split("&", &over, ""));
    assert!(split("&", "=", &format!(r#","prefix":"{at}""#)));
    assert!(!split("&", "=", &format!(r#","prefix":"{over}""#)));
    assert!(split("&", "=", &format!(r#","trim_key":"{at}""#)));
    assert!(!split("&", "=", &format!(r#","trim_key":"{over}""#)));
    assert!(split("&", "=", &format!(r#","trim_value":"{at}""#)));
    assert!(!split("&", "=", &format!(r#","trim_value":"{over}""#)));
    let keys = |n: usize| {
        let list: Vec<String> = (0..n).map(|i| format!("\"k{i}\"")).collect();
        split(
            "&",
            "=",
            &format!(r#","include_keys":[{}]"#, list.join(",")),
        )
    };
    assert!(keys(4096));
    assert!(!keys(4097));
}
