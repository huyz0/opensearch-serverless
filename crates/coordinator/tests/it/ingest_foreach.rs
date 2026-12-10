//! docs/specs/ingest-foreach: the `foreach` processor.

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

fn each(inner: &str) -> String {
    format!(r#"{{"foreach":{{"field":"l","processor":{inner}}}}}"#)
}

// AC-1
#[test]
fn each_element_is_rewritten_through_the_value_field() {
    let upper = each(r#"{"uppercase":{"field":"_ingest._value"}}"#);
    assert_eq!(
        run(&upper, r#"{"l":["a","b"]}"#).unwrap(),
        r#"{"l":["A","B"]}"#
    );
    let convert = each(r#"{"convert":{"field":"_ingest._value","type":"integer"}}"#);
    assert_eq!(
        run(&convert, r#"{"l":["1","2","3"]}"#).unwrap(),
        r#"{"l":[1,2,3]}"#
    );
    // An object element is reached by a path under the value.
    let nested = each(r#"{"uppercase":{"field":"_ingest._value.s"}}"#);
    assert_eq!(
        run(&nested, r#"{"l":[{"s":"a"},{"s":"b","t":1}]}"#).unwrap(),
        r#"{"l":[{"s":"A"},{"s":"B","t":1}]}"#
    );
    // An empty list stays empty; the other fields are untouched.
    assert_eq!(
        run(&upper, r#"{"l":[],"k":1}"#).unwrap(),
        r#"{"l":[],"k":1}"#
    );
    // An inner processor that fails but is ignored leaves that element as it was.
    let lenient =
        each(r#"{"convert":{"field":"_ingest._value","type":"integer","ignore_failure":true}}"#);
    assert_eq!(
        run(&lenient, r#"{"l":["1","x"]}"#).unwrap(),
        r#"{"l":[1,"x"]}"#
    );
}

// AC-2
#[test]
fn the_working_value_field_never_stays_in_the_document() {
    let upper = each(r#"{"uppercase":{"field":"_ingest._value"}}"#);
    let out = run(&upper, r#"{"l":["a"]}"#).unwrap();
    assert!(!out.contains("_ingest"), "{out}");
    // A field the document already had by that name is put back.
    assert_eq!(
        run(&upper, r#"{"l":["a"],"_ingest":{"x":1}}"#).unwrap(),
        r#"{"l":["A"],"_ingest":{"x":1}}"#
    );
    // A failure ignored at the foreach leaves the list as it was and no `_ingest`.
    let failing = r#"{"foreach":{"field":"l","ignore_failure":true,"processor":{"convert":{"field":"_ingest._value","type":"integer"}}}}"#;
    let out = run(failing, r#"{"l":["1","x"]}"#).unwrap();
    assert_eq!(out, r#"{"l":["1","x"]}"#);
}

// AC-3
#[test]
fn an_inner_failure_fails_the_processor_with_its_message() {
    let convert = each(r#"{"convert":{"field":"_ingest._value","type":"integer"}}"#);
    let err = run(&convert, r#"{"l":["1","x"]}"#).unwrap_err();
    assert!(err.contains("x"), "{err}");
    // The foreach's own on_failure runs.
    let handled = r#"{"foreach":{"field":"l","processor":{"convert":{"field":"_ingest._value","type":"integer"}},"on_failure":[{"set":{"field":"failed","value":true}}]}}"#;
    assert_eq!(
        run(handled, r#"{"l":["x"]}"#).unwrap(),
        r#"{"l":["x"],"failed":true}"#
    );
}

// AC-4
#[test]
fn foreach_nests_and_each_level_sees_its_own_value() {
    let inner = r#"{"foreach":{"field":"_ingest._value","processor":{"uppercase":{"field":"_ingest._value"}}}}"#;
    assert_eq!(
        run(&each(inner), r#"{"l":[["a","b"],["c"]]}"#).unwrap(),
        r#"{"l":[["A","B"],["C"]]}"#
    );
}

// AC-5
#[test]
fn a_missing_null_or_non_list_field_fails_as_java_does() {
    let p = each(r#"{"uppercase":{"field":"_ingest._value"}}"#);
    assert_eq!(
        run(&p, "{}").unwrap_err(),
        "field [l] not present as part of path [l]"
    );
    assert_eq!(
        run(&p, r#"{"l":null}"#).unwrap_err(),
        "field [l] is null, cannot process it."
    );
    assert_eq!(
        run(&p, r#"{"l":"a"}"#).unwrap_err(),
        "field [l] of type [java.lang.String] cannot be cast to [java.util.List]"
    );
    let ignore = r#"{"foreach":{"field":"l","ignore_missing":true,"processor":{"uppercase":{"field":"_ingest._value"}}}}"#;
    assert_eq!(run(ignore, "{}").unwrap(), "{}");
    assert_eq!(run(ignore, r#"{"l":null}"#).unwrap(), r#"{"l":null}"#);
}

// AC-6
#[test]
fn a_definition_java_refuses_is_refused() {
    assert!(
        refused(r#"{"foreach":{"field":"l"}}"#)
            .contains("[processor] required property is missing for processor [foreach]")
    );
    assert!(
        refused(r#"{"foreach":{"processor":{"trim":{"field":"a"}}}}"#)
            .contains("[field] required property is missing for processor [foreach]")
    );
    assert!(
        refused(r#"{"foreach":{"field":"l","processor":{"trim":{"field":"a"},"lowercase":{"field":"a"}}}}"#)
            .contains("Must specify exactly one processor type")
    );
    assert!(
        refused(r#"{"foreach":{"field":"l","processor":{}}}"#)
            .contains("Must specify exactly one processor type")
    );
    assert!(refused(r#"{"foreach":{"field":"l","processor":5}}"#).contains("isn't a map"));
    assert!(
        refused(r#"{"foreach":{"field":"l","processor":{"nope":{}}}}"#)
            .contains("processor type [nope] is not supported")
    );
    assert!(
        refused(
            r#"{"foreach":{"field":"l","processor":{"trim":{"field":"a"}},"ignore_missing":1}}"#
        )
        .contains("[ignore_missing] must be a boolean")
    );
    // Nesting is bounded.
    let mut nested = String::from(r#"{"trim":{"field":"a"}}"#);
    for _ in 0..12 {
        nested = format!(r#"{{"foreach":{{"field":"l","processor":{nested}}}}}"#);
    }
    assert!(refused(&nested).contains("nested too deeply"));
    // Eight levels are fine.
    let mut ok = String::from(r#"{"trim":{"field":"a"}}"#);
    for _ in 0..7 {
        ok = format!(r#"{{"foreach":{{"field":"l","processor":{ok}}}}}"#);
    }
    Pipeline::compile(format!(r#"{{"processors":[{ok}]}}"#).as_bytes()).expect("fits");
}
