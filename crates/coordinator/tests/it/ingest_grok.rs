//! docs/specs/ingest-grok: the `grok` processor, as `ingest-common` runs it.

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

fn grok(patterns: &str, extra: &str) -> String {
    format!(r#"{{"grok":{{"field":"m","patterns":{patterns}{extra}}}}}"#)
}

// AC-1
#[test]
fn named_captures_are_written_as_strings_and_unnamed_ones_are_not() {
    let p = grok(r#"["%{WORD:verb} %{NOTSPACE:path} %{WORD}"]"#, "");
    assert_eq!(
        one(&p, r#"{"m":"GET /a/b HTTP"}"#).unwrap(),
        r#"{"m":"GET /a/b HTTP","verb":"GET","path":"/a/b"}"#
    );
}

// AC-2
#[test]
fn a_type_converts_the_capture_and_a_bad_number_fails_the_document() {
    let p = grok(
        r#"["%{INT:status:int} %{INT:big:long} %{NUMBER:ratio:float} %{NUMBER:exact:double} %{WORD:flag:boolean} %{WORD:s:string} %{WORD:other:nonsense}"]"#,
        "",
    );
    assert_eq!(
        one(&p, r#"{"m":"200 9999999999 0.1 2 TRUE yes no"}"#).unwrap(),
        r#"{"m":"200 9999999999 0.1 2 TRUE yes no","status":200,"big":9999999999,"ratio":0.1,"exact":2.0,"flag":true,"s":"yes","other":"no"}"#
    );
    let narrow = grok(r#"["%{NUMBER:n:int}"]"#, "");
    assert_eq!(
        one(&narrow, r#"{"m":"99999999999"}"#).unwrap_err(),
        r#"For input string: "99999999999""#
    );
    assert_eq!(
        one(&narrow, r#"{"m":"1.5"}"#).unwrap_err(),
        r#"For input string: "1.5""#
    );
}

// AC-3
#[test]
fn the_first_pattern_that_matches_wins_and_none_fails() {
    let p = grok(r#"["%{INT:a}-%{INT:b}","%{WORD:w}"]"#, "");
    assert_eq!(
        one(&p, r#"{"m":"7-8"}"#).unwrap(),
        r#"{"m":"7-8","a":"7","b":"8"}"#
    );
    assert_eq!(
        one(&p, r#"{"m":"hello"}"#).unwrap(),
        r#"{"m":"hello","w":"hello"}"#
    );
    assert_eq!(
        one(&grok(r#"["^%{INT:a}$"]"#, ""), r#"{"m":"x"}"#).unwrap_err(),
        "Provided Grok expressions do not match field value: [x]"
    );
}

// AC-4
#[test]
fn a_definition_adds_a_pattern_and_replaces_a_built_in_one() {
    let p = grok(
        r#"["%{ID:id} %{WORD:w}"]"#,
        r#","pattern_definitions":{"ID":"[a-z]{3}\\d+","WORD":"x+"}"#,
    );
    assert_eq!(
        one(&p, r#"{"m":"abc12 xxx"}"#).unwrap(),
        r#"{"m":"abc12 xxx","id":"abc12","w":"xxx"}"#
    );
}

// AC-5
#[test]
fn nested_patterns_keep_their_captures_and_dotted_names_make_objects() {
    let p = grok(r#"["%{COMMONAPACHELOG}"]"#, "");
    let out = one(
        &p,
        r#"{"m":"127.0.0.1 - frank [10/Oct/2000:13:55:36 -0700] \"GET /a.gif HTTP/1.0\" 200 2326"}"#,
    )
    .unwrap();
    for part in [
        r#""clientip":"127.0.0.1""#,
        r#""auth":"frank""#,
        r#""verb":"GET""#,
        r#""httpversion":"1.0""#,
        r#""response":"200""#,
        r#""bytes":"2326""#,
    ] {
        assert!(out.contains(part), "{part} in {out}");
    }
    let dotted = grok(r#"["%{WORD:http.verb}"]"#, "");
    assert_eq!(
        one(&dotted, r#"{"m":"GET"}"#).unwrap(),
        r#"{"m":"GET","http":{"verb":"GET"}}"#
    );
}

// AC-6
#[test]
fn a_group_that_did_not_match_writes_nothing_and_a_repeated_name_takes_the_first_match() {
    let p = grok(r#"["a(?:%{INT:n})?b"]"#, "");
    assert_eq!(one(&p, r#"{"m":"ab"}"#).unwrap(), r#"{"m":"ab"}"#);
    let twice = grok(r#"["(?:%{INT:n}x|%{WORD:n}!)"]"#, "");
    assert_eq!(
        one(&twice, r#"{"m":"abc!"}"#).unwrap(),
        r#"{"m":"abc!","n":"abc"}"#
    );
}

// AC-7
#[test]
fn a_missing_field_null_or_a_non_string_fails_unless_ignore_missing_skips_it() {
    let p = grok(r#"["%{WORD:w}"]"#, "");
    assert_eq!(
        one(&p, r#"{"x":1}"#).unwrap_err(),
        "field [m] not present as part of path [m]"
    );
    assert_eq!(
        one(&p, r#"{"m":null}"#).unwrap_err(),
        "field [m] is null, cannot process it."
    );
    assert_eq!(
        one(&p, r#"{"m":5}"#).unwrap_err(),
        "field [m] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    let skip = grok(r#"["%{WORD:w}"]"#, r#","ignore_missing":true"#);
    assert_eq!(one(&skip, r#"{"x":1}"#).unwrap(), r#"{"x":1}"#);
    assert_eq!(one(&skip, r#"{"m":null}"#).unwrap(), r#"{"m":null}"#);
}

// AC-8
#[test]
fn bad_definitions_are_refused_with_the_library_messages() {
    let missing = refused(&grok(r#"["%{NOPE:x}"]"#, ""));
    assert!(
        missing.contains("Unable to find pattern [NOPE] in Grok's pattern dictionary"),
        "{missing}"
    );
    assert!(missing.starts_with("[patterns] Invalid regex pattern found in: [%{NOPE:x}]."));
    let direct = refused(&grok(
        r#"["%{A:x}"]"#,
        r#","pattern_definitions":{"A":"%{A}"}"#,
    ));
    assert!(
        direct.contains("circular reference in pattern back [A]"),
        "{direct}"
    );
    let loops = refused(&grok(
        r#"["%{A:x}"]"#,
        r#","pattern_definitions":{"A":"%{B}","B":"%{A}"}"#,
    ));
    assert!(loops.contains("circular reference in pattern"), "{loops}");
    assert!(refused(&grok("[]", "")).contains("[patterns] List of patterns must not be empty"));
    assert!(refused(r#"{"grok":{"field":"m"}}"#).contains("[patterns] required"));
    assert!(refused(&grok(r#"["("]"#, "")).contains("Invalid regex pattern"));
}

// AC-9
#[test]
fn options_this_node_does_not_run_are_refused() {
    for extra in [r#","trace_match":true"#, r#","capture_all_matches":true"#] {
        let why = refused(&grok(r#"["%{WORD:w}"]"#, extra));
        assert!(why.contains("does not run"), "{why}");
    }
    let off = grok(r#"["%{WORD:w}"]"#, r#","trace_match":false"#);
    assert!(one(&off, r#"{"m":"a"}"#).is_ok());
    assert!(refused(&grok(r#"["%{WORD:w}"]"#, r#","bogus":1"#)).contains("does not support"));
}

// AC-10
#[test]
fn a_pattern_that_backtracks_without_end_fails_the_document_rather_than_hanging() {
    let p = grok(r#"["^(a+)+$"]"#, "");
    let text = format!(r#"{{"m":"{}b"}}"#, "a".repeat(64));
    let why = one(&p, &text).unwrap_err();
    assert!(why.starts_with("grok pattern matching failed"), "{why}");
}

// AC-11
#[test]
fn lookbehind_and_atomic_groups_run_as_the_library_does() {
    let p = grok(r#"["(?<=id=)(?>%{INT:id})(?!\\d)"]"#, "");
    assert_eq!(
        one(&p, r#"{"m":"id=42 x"}"#).unwrap(),
        r#"{"m":"id=42 x","id":"42"}"#
    );
}

// AC-12
#[test]
fn an_expansion_over_its_size_is_refused() {
    let mut defs = vec![format!(r#""D0":"{}""#, "x".repeat(4_000))];
    for n in 1..8 {
        defs.push(format!(r#""D{n}":"%{{D{}}}%{{D{}}}""#, n - 1, n - 1));
    }
    let p = grok(
        r#"["%{D7}"]"#,
        &format!(r#","pattern_definitions":{{{}}}"#, defs.join(",")),
    );
    assert!(refused(&p).contains("expanded pattern is over"));
}

// AC-13
#[test]
fn a_field_named_by_two_captures_holds_a_list() {
    let p = grok(r#"["%{WORD:a} %{NUMBER:a} %{INT:a}"]"#, "");
    assert_eq!(
        one(&p, r#"{"m":"x 5 7"}"#).unwrap(),
        r#"{"m":"x 5 7","a":["x","5","7"]}"#
    );
}

// AC-14
#[test]
fn matching_work_is_bounded_unanchored_and_by_text_size() {
    let p = grok(r#"["(x+x+)+y"]"#, "");
    let text = format!(r#"{{"m":"{}"}}"#, "xxxxxxxxxxxxxxxx ".repeat(10_000));
    let start = std::time::Instant::now();
    let why = one(&p, &text).unwrap_err();
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    assert!(why.starts_with("grok pattern matching failed"), "{why}");
    let huge = format!(r#"{{"m":"{}"}}"#, "a".repeat(300_000));
    assert!(
        one(&grok(r#"["a"]"#, ""), &huge)
            .unwrap_err()
            .contains("is over 262144 bytes")
    );
}

// AC-15
#[test]
fn text_with_multibyte_characters_is_captured_whole_and_leftmost_alternative_wins() {
    let p = grok(r#"["%{DATA:a}é%{GREEDYDATA:b}"]"#, "");
    assert_eq!(
        one(&p, r#"{"m":"日本é語"}"#).unwrap_or_else(|e| panic!("{e}")),
        r#"{"m":"日本é語","a":"日本","b":"語"}"#
    );
    let two = grok(r#"["z%{INT:y}","a%{INT:x}"]"#, "");
    assert_eq!(
        one(&two, r#"{"m":"a1 z2"}"#).unwrap(),
        r#"{"m":"a1 z2","x":"1"}"#
    );
}
