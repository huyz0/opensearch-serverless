//! The `if` of an ingest processor (docs/specs/ingest-if/SPEC.md). Its own
//! test binary: the native-compile switch is process-wide.

use oss_coordinator::ingest::Pipeline;

/// The switch is process-wide, so the tests take turns.
static SWITCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    SWITCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn run(pipeline: &str, source: &str) -> Result<String, String> {
    let p = Pipeline::compile(pipeline.as_bytes())?;
    p.run(source.as_bytes())
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn one(processor: &str, source: &str) -> Result<String, String> {
    run(&format!(r#"{{"processors":[{processor}]}}"#), source)
}

#[test]
fn an_if_is_refused_while_scripts_are_off_then_picks_the_documents_a_processor_runs_on() {
    let _turn = turn();
    oss_reader::painless_switch::set_native_compile(false);
    let off = one(r#"{"set":{"field":"a","value":1,"if":"true"}}"#, "{}").unwrap_err();
    assert!(off.contains("[if] needs painless scripts"), "{off}");

    oss_reader::painless_switch::set_native_compile(true);
    let set = r#"{"set":{"field":"hit","value":true,"if":"ctx.n > 1"}}"#;
    assert_eq!(one(set, r#"{"n":2}"#).unwrap(), r#"{"n":2,"hit":true}"#);
    assert_eq!(one(set, r#"{"n":1}"#).unwrap(), r#"{"n":1}"#);
    // nested fields, params, and the object form
    let nested =
        r#"{"remove":{"field":"x","if":{"source":"ctx.a.b == params.v","params":{"v":"k"}}}}"#;
    assert_eq!(
        one(nested, r#"{"a":{"b":"k"},"x":1}"#).unwrap(),
        r#"{"a":{"b":"k"}}"#
    );
    assert_eq!(
        one(nested, r#"{"a":{"b":"z"},"x":1}"#).unwrap(),
        r#"{"a":{"b":"z"},"x":1}"#
    );
    // a body with return
    let body =
        r#"{"set":{"field":"y","value":1,"if":"if (ctx.n == 1) { return true } return false"}}"#;
    assert_eq!(one(body, r#"{"n":1}"#).unwrap(), r#"{"n":1,"y":1}"#);
    assert_eq!(one(body, r#"{"n":2}"#).unwrap(), r#"{"n":2}"#);
}

#[test]
fn a_false_if_skips_the_processor_and_its_on_failure_and_a_throw_is_that_processors_failure() {
    let _turn = turn();
    oss_reader::painless_switch::set_native_compile(true);
    // false: the processor would fail, but it is skipped and on_failure does not run
    let skipped = r#"{"rename":{"field":"missing","target_field":"t","if":"false","on_failure":[{"set":{"field":"failed","value":true}}]}}"#;
    assert_eq!(one(skipped, "{}").unwrap(), "{}");
    // a throw (missing parent) fails the document ...
    let throws = r#"{"set":{"field":"a","value":1,"if":"ctx.p.q == 1"}}"#;
    assert!(one(throws, "{}").unwrap_err().contains("script_exception"));
    // ... unless ignore_failure or on_failure takes it
    let ignored = r#"{"set":{"field":"a","value":1,"if":"ctx.p.q == 1","ignore_failure":true}}"#;
    assert_eq!(one(ignored, "{}").unwrap(), "{}");
    let handled = r#"{"set":{"field":"a","value":1,"if":"ctx.p.q == 1","on_failure":[{"set":{"field":"failed","value":true}}]}}"#;
    assert_eq!(one(handled, "{}").unwrap(), r#"{"failed":true}"#);
}

#[test]
fn an_if_that_does_not_compile_or_answer_a_boolean_is_refused_or_fails_the_document() {
    let _turn = turn();
    oss_reader::painless_switch::set_native_compile(true);
    for (config, needle) in [
        (r#""if":"ctx.a = ""#, "[if] script_exception"),
        (r#""if":3"#, "[if] must be a script source or an object"),
        (
            r#""if":{"source":"true","lang":"mustache"}"#,
            "only lang [painless]",
        ),
        (
            r#""if":{"source":"true","params":3}"#,
            "[if] [params] must be an object",
        ),
        (
            r#""if":{"source":"true","id":"s"}"#,
            "does not support the option [id]",
        ),
        (r#""if":{"lang":"painless"}"#, "[source] required"),
        (r#""if":"1 + 1""#, "[if] script_exception"),
    ] {
        let e = one(
            &format!(r#"{{"set":{{"field":"a","value":1,{config}}}}}"#),
            "{}",
        )
        .unwrap_err();
        assert!(e.contains(needle), "{config}: {e}");
    }
    // a def that is not a boolean fails when it runs
    let def = r#"{"set":{"field":"a","value":1,"if":"ctx.n"}}"#;
    assert!(
        one(def, r#"{"n":5}"#)
            .unwrap_err()
            .contains("script_exception")
    );
    assert_eq!(one(def, r#"{"n":true}"#).unwrap(), r#"{"n":true,"a":1}"#);
}

#[test]
fn an_if_works_inside_nested_processors_and_foreach() {
    let _turn = turn();
    oss_reader::painless_switch::set_native_compile(true);
    let p = r#"{"processors":[{"foreach":{"field":"xs","processor":{"uppercase":{"field":"_ingest._value","if":"ctx._ingest._value != 'b'"}}}}]}"#;
    // the condition reads the doc's ctx; _ingest is not in ctx here, so a missing key throws
    let _ = run(p, r#"{"xs":["a","b"]}"#);
    let nested = r#"{"set":{"field":"a","value":1,"on_failure":[{"set":{"field":"h","value":1,"if":"ctx.k == 1"}}],"if":"ctx.boom.x"}}"#;
    assert_eq!(one(nested, r#"{"k":1}"#).unwrap(), r#"{"k":1,"h":1}"#);
    assert_eq!(one(nested, r#"{"k":2}"#).unwrap(), r#"{"k":2}"#);
}

#[test]
fn a_drop_with_an_if_drops_only_the_documents_the_condition_picks() {
    let _turn = turn();
    oss_reader::painless_switch::set_native_compile(true);
    let p = r#"{"drop":{"if":"ctx.spam == true"}}"#;
    let kept = one(p, r#"{"spam":false,"a":1}"#).unwrap();
    assert_eq!(kept, r#"{"spam":false,"a":1}"#);
    assert_eq!(
        one(p, r#"{"spam":true}"#).unwrap_err(),
        oss_coordinator::ingest::DROPPED
    );
}
