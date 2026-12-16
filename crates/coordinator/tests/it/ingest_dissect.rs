//! docs/specs/ingest-dissect: the `dissect` processor.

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

/// The fields `pattern` leaves behind for `line`, sorted, without the source `m`.
fn dissect(pattern: &str, extra: &str, line: &str) -> Result<String, String> {
    let processor = format!(r#"{{"dissect":{{"field":"m","pattern":"{pattern}"{extra}}}}}"#);
    let out = run(&processor, &format!(r#"{{"m":"{line}"}}"#))?;
    Ok(out.replacen(&format!(r#""m":"{line}""#), "", 1))
}

fn sep(s: &str) -> String {
    format!(r#","append_separator":"{s}""#)
}

// AC-1
#[test]
fn keys_and_delimiters_cut_the_line() {
    assert_eq!(
        dissect("%{a} %{b}", "", "foo bar").unwrap(),
        r#"{,"a":"foo","b":"bar"}"#
    );
    // The last key takes the rest of the line.
    assert_eq!(
        dissect("%{a} %{b}", "", "x y z").unwrap(),
        r#"{,"a":"x","b":"y z"}"#
    );
    // A leading delimiter must be there; a trailing one must be found.
    assert_eq!(dissect("[%{a}]", "", "[foo]").unwrap(), r#"{,"a":"foo"}"#);
    assert!(
        dissect("[%{a}]", "", "foo]")
            .unwrap_err()
            .contains("Unable to find match")
    );
    assert_eq!(dissect("%{a},", "", "x,").unwrap(), r#"{,"a":"x"}"#);
    assert!(dissect("%{a},", "", "x").is_err());
    // A multi-byte delimiter and multi-byte values.
    assert_eq!(
        dissect("%{a}é%{b}", "", "xéy").unwrap(),
        r#"{,"a":"x","b":"y"}"#
    );
    assert_eq!(
        dissect("%{a} %{b}", "", "ü ö").unwrap(),
        r#"{,"a":"ü","b":"ö"}"#
    );
    // A delimiter only partly present is not one.
    assert_eq!(
        dissect("%{a}ab%{b}", "", "xaaby").unwrap(),
        r#"{,"a":"xa","b":"y"}"#
    );
    // A nested name is set as a path; a repeated name keeps the last value.
    assert_eq!(
        dissect("%{p.q} %{r}", "", "1 2").unwrap(),
        r#"{,"p":{"q":"1"},"r":"2"}"#
    );
    assert_eq!(dissect("%{a} %{a}", "", "x y").unwrap(), r#"{,"a":"y"}"#);
    // Keys with no delimiter between them cannot match.
    assert!(dissect("%{a}%{b}", "", "xy").is_err());
    // Text before a line terminator ahead of the first key is ignored, as Java does.
    assert_eq!(dissect(r"a\n%{x}", "", "q").unwrap(), r#"{,"x":"q"}"#);
}

// AC-2
#[test]
fn consecutive_delimiters_make_empty_values_unless_padded() {
    assert_eq!(
        dissect("%{a},%{b},%{c},%{d}", "", "foo,,,").unwrap(),
        r#"{,"a":"foo","b":"","c":"","d":""}"#
    );
    // Once the keys are used up the rest of the line is dropped.
    assert_eq!(
        dissect("%{a},%{b}", "", "x,,y").unwrap(),
        r#"{,"a":"x","b":""}"#
    );
    assert_eq!(
        dissect("%{a->} %{b}", "", "foo     bar").unwrap(),
        r#"{,"a":"foo","b":"bar"}"#
    );
    assert_eq!(
        dissect("%{->} %{b}", "", "foo bar").unwrap(),
        r#"{,"b":"bar"}"#
    );
    // A key left unmatched fails the whole dissect.
    assert!(dissect("%{a},%{b},%{c}", "", "x,y").is_err());
}

// AC-3
#[test]
fn append_keys_join_in_order_with_the_separator() {
    assert_eq!(
        dissect("%{+a} %{+a}", &sep("-"), "x y").unwrap(),
        r#"{,"a":"x-y"}"#
    );
    assert_eq!(
        dissect("%{+a/2} %{+a/1}", &sep(","), "x y").unwrap(),
        r#"{,"a":"y,x"}"#
    );
    // Without a separator the values run together.
    assert_eq!(dissect("%{+a} %{+a}", "", "x y").unwrap(), r#"{,"a":"xy"}"#);
    // A plain key of an append name joins too, in line order.
    assert_eq!(
        dissect("%{+a} %{a}", &sep(","), "x y").unwrap(),
        r#"{,"a":"x,y"}"#
    );
    // A plain append sorts before a numbered one (its order starts far below zero).
    assert_eq!(
        dissect("%{+a/1} %{+a}", &sep(","), "x y").unwrap(),
        r#"{,"a":"y,x"}"#
    );
    assert_eq!(
        dissect("%{+a/1->} %{+a/2}", "", "x    y").unwrap(),
        r#"{,"a":"xy"}"#
    );
    assert_eq!(
        dissect("%{+a} %{b}", &sep(","), "x y").unwrap(),
        r#"{,"b":"y","a":"x"}"#
    );
}

// AC-4
#[test]
fn reference_keys_name_a_field_by_a_value() {
    assert_eq!(dissect("%{*a}=%{&a}", "", "k=v").unwrap(), r#"{,"k":"v"}"#);
    assert_eq!(dissect("%{&a}=%{*a}", "", "v=k").unwrap(), r#"{,"k":"v"}"#);
    assert_eq!(
        dissect("%{*a}=%{&a} %{*b}=%{&b}", "", "k=v p=q").unwrap(),
        r#"{,"k":"v","p":"q"}"#
    );
}

// AC-5
#[test]
fn skipped_keys_are_read_and_dropped() {
    assert_eq!(dissect("%{?a} %{b}", "", "x y").unwrap(), r#"{,"b":"y"}"#);
    assert_eq!(dissect("%{} %{b}", "", "x y").unwrap(), r#"{,"b":"y"}"#);
    assert_eq!(
        dissect("%{?a->} %{b}", "", "x   y").unwrap(),
        r#"{,"b":"y"}"#
    );
}

// AC-6
#[test]
fn a_pattern_java_refuses_is_refused_with_its_message() {
    let p = |pattern: &str| {
        refused(&format!(
            r#"{{"dissect":{{"field":"m","pattern":"{pattern}"}}}}"#
        ))
    };
    assert!(
        p("foo").contains(
            "Unable to parse pattern: foo Reason: Unable to find any keys or delimiters."
        )
    );
    assert!(p("%{a").contains("Unable to find any keys or delimiters."));
    assert!(p("%{?a}").contains("Unable to find any keys or delimiters."));
    assert!(
        p("%{+*a}")
            .contains("Unable to parse key: +*a Reason: multiple modifiers are not allowed.")
    );
    assert!(p("%{+a+b}").contains("multiple modifiers are not allowed."));
    assert!(p("%{+a/1/2}").contains("multiple modifiers are not allowed."));
    assert!(p("%{+}").contains("Reason: The key name could be determined"));
    assert!(p("%{*}=%{&}").contains("The key name could be determined"));
    assert!(p("%{a/1}").contains("The key name could be determined"));
    assert!(p("%{+a/x}").contains("The key name could be determined"));
    assert!(p("%{+/2}").contains("The key name could be determined"));
    assert!(p("%{+a/40000}").contains("append order"));
    assert!(p("%{+a/32768}").contains("append order"));
    let alone = p("%{*a} %{b}");
    assert!(alone.contains(
        "Found invalid key/reference associations: 'a' Please ensure each '*<key>' is matched with a matching '&<key>"
    ));
    assert!(p("%{*a} %{*a}").contains("invalid key/reference associations"));
    assert!(p("%{&a} %{&a}").contains("invalid key/reference associations"));
    assert!(p("%{*a} %{&a} %{&a}").contains("invalid key/reference associations"));
    // 32767 is the largest order.
    Pipeline::compile(
        br#"{"processors":[{"dissect":{"field":"m","pattern":"%{+a/32767} %{+a/1}"}}]}"#,
    )
    .expect("32767 fits");
}

// AC-7
#[test]
fn a_line_that_does_not_match_fails_naming_pattern_and_source() {
    let err = dissect("%{a},%{b}", "", "nothing").unwrap_err();
    assert_eq!(
        err,
        "Unable to find match for dissect pattern: %{a},%{b} against source: nothing"
    );
    assert!(dissect("%{a} %{b}", "", "").is_err());
    // A line no longer than the leading delimiter does not match.
    assert!(dissect("[%{a}", "", "[").is_err());
    assert_eq!(dissect("[%{a}", "", "[x").unwrap(), r#"{,"a":"x"}"#);
}

// AC-8
#[test]
fn a_missing_null_or_non_string_field_fails_as_java_does() {
    let p = r#"{"dissect":{"field":"m","pattern":"%{a}"}}"#;
    assert_eq!(
        run(p, "{}").unwrap_err(),
        "field [m] not present as part of path [m]"
    );
    assert_eq!(
        run(p, r#"{"m":null}"#).unwrap_err(),
        "field [m] is null, cannot process it."
    );
    assert!(
        run(p, r#"{"m":5}"#)
            .unwrap_err()
            .contains("cannot be cast to [java.lang.String]")
    );
    let ignore = r#"{"dissect":{"field":"m","pattern":"%{a}","ignore_missing":true}}"#;
    assert_eq!(run(ignore, "{}").unwrap(), "{}");
    assert_eq!(run(ignore, r#"{"m":null}"#).unwrap(), r#"{"m":null}"#);
}

// AC-9
#[test]
fn a_definition_missing_a_required_property_is_refused() {
    assert!(
        refused(r#"{"dissect":{"pattern":"%{a}"}}"#)
            .contains("[field] required property is missing for processor [dissect]")
    );
    assert!(
        refused(r#"{"dissect":{"field":"m"}}"#)
            .contains("[pattern] required property is missing for processor [dissect]")
    );
    assert!(
        refused(r#"{"dissect":{"field":"m","pattern":"%{a}","append_separator":1}}"#)
            .contains("[append_separator] property isn't a string")
    );
    assert!(
        refused(r#"{"dissect":{"field":"m","pattern":"%{a}","ignore_missing":"yes"}}"#)
            .contains("[ignore_missing] must be a boolean")
    );
    assert!(refused(r#"{"dissect":{"field":"m","pattern":"%{a}","bogus":1}}"#).contains("bogus"));
    assert!(
        refused("{\"dissect\":{\"field\":\"m\",\"pattern\":\"%{a\\n}\"}}")
            .contains("line terminator")
    );
}
