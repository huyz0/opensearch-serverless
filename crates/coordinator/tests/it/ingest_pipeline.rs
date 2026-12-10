//! docs/specs/ingest-pipeline: the `pipeline` processor.

use std::collections::HashMap;
use std::sync::Arc;

use oss_coordinator::ingest::{Pipeline, Pipelines};

/// Stored pipelines by id, as definitions; a definition that does not compile
/// answers its reason.
struct Stored(HashMap<String, Result<Arc<Pipeline>, String>>);

impl Stored {
    fn of(defs: &[(&str, &str)]) -> Self {
        Self(
            defs.iter()
                .map(|(id, def)| {
                    (
                        (*id).to_owned(),
                        Pipeline::compile(def.as_bytes()).map(Arc::new),
                    )
                })
                .collect(),
        )
    }
}

impl Pipelines for Stored {
    fn get(&self, name: &str) -> Option<Result<Arc<Pipeline>, String>> {
        self.0.get(name).cloned()
    }
}

fn call(name: &str) -> String {
    format!(r#"{{"pipeline":{{"name":"{name}"}}}}"#)
}

fn def(processors: &[String]) -> String {
    format!(r#"{{"processors":[{}]}}"#, processors.join(","))
}

fn set(field: &str) -> String {
    format!(r#"{{"set":{{"field":"{field}","value":1}}}}"#)
}

/// Runs the stored pipeline `own` over `source`.
fn run(stored: &Stored, own: &str, source: &str) -> Result<String, String> {
    let pipeline = stored.get(own).expect("stored").expect("compiles");
    pipeline
        .run_in(source.as_bytes(), None, stored, own)
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn refused(processor: &str) -> String {
    Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes()).expect_err("refused")
}

// AC-1
#[test]
fn the_named_pipeline_runs_over_the_same_document_in_place() {
    let stored = Stored::of(&[
        ("outer", &def(&[set("a"), call("inner"), set("c")])),
        ("inner", &def(&[set("b")])),
    ]);
    assert_eq!(
        run(&stored, "outer", "{}").unwrap(),
        r#"{"a":1,"b":1,"c":1}"#
    );
    // A pipeline may be called twice in a row: the second call is not a cycle.
    let twice = Stored::of(&[
        ("outer", &def(&[call("inner"), call("inner")])),
        ("inner", &def(&[set("b")])),
    ]);
    assert_eq!(run(&twice, "outer", "{}").unwrap(), r#"{"b":1}"#);
    // Pipelines nest.
    let deep = Stored::of(&[
        ("a", &def(&[call("b")])),
        ("b", &def(&[call("c")])),
        ("c", &def(&[set("z")])),
    ]);
    assert_eq!(run(&deep, "a", "{}").unwrap(), r#"{"z":1}"#);
}

// AC-2
#[test]
fn a_missing_pipeline_fails_as_the_server_does() {
    let stored = Stored::of(&[("outer", &def(&[call("nope")]))]);
    assert_eq!(
        run(&stored, "outer", "{}").unwrap_err(),
        "Pipeline processor configured for non-existent pipeline [nope]"
    );
    // With no stored pipelines at all, `Pipeline::run` finds none either.
    let alone = Pipeline::compile(def(&[call("x")]).as_bytes()).expect("compiles");
    assert_eq!(
        alone.run(b"{}").unwrap_err(),
        "Pipeline processor configured for non-existent pipeline [x]"
    );
    // A stored pipeline that does not compile fails with its reason.
    let broken = Stored::of(&[("outer", &def(&[call("bad")])), ("bad", "{")]);
    assert_eq!(
        run(&broken, "outer", "{}").unwrap_err(),
        "the pipeline is not a JSON object"
    );
}

// AC-3
#[test]
fn a_pipeline_that_calls_itself_or_loops_is_a_cycle() {
    let own = Stored::of(&[("a", &def(&[call("a")]))]);
    assert_eq!(
        run(&own, "a", "{}").unwrap_err(),
        "Cycle detected for pipeline: a"
    );
    let ring = Stored::of(&[("a", &def(&[call("b")])), ("b", &def(&[call("a")]))]);
    assert_eq!(
        run(&ring, "a", "{}").unwrap_err(),
        "Cycle detected for pipeline: a"
    );
    assert_eq!(
        run(&ring, "b", "{}").unwrap_err(),
        "Cycle detected for pipeline: b"
    );
}

// AC-4
#[test]
fn nesting_is_bounded_at_thirty_two() {
    // p0 calls p1 calls ... calls the last, which sets a field.
    let chain = |last: usize| {
        let defs: Vec<(String, String)> = (0..=last)
            .map(|i| {
                let body = if i == last {
                    def(&[set("end")])
                } else {
                    def(&[call(&format!("p{}", i + 1))])
                };
                (format!("p{i}"), body)
            })
            .collect();
        let refs: Vec<(&str, &str)> = defs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        Stored::of(&refs)
    };
    assert_eq!(run(&chain(31), "p0", "{}").unwrap(), r#"{"end":1}"#);
    assert_eq!(
        run(&chain(32), "p0", "{}").unwrap_err(),
        "pipelines are nested more than 32 deep at [p32]"
    );
}

// AC-5
#[test]
fn failures_are_handled_where_they_happen() {
    let failing = def(&[r#"{"fail":{"message":"boom"}}"#.to_owned()]);
    let stored = Stored::of(&[
        ("outer", &def(&[call("inner")])),
        (
            "handled",
            &def(&[format!(
                r#"{{"pipeline":{{"name":"inner","on_failure":[{}]}}}}"#,
                set("caught")
            )]),
        ),
        (
            "ignored",
            &def(&[
                r#"{"pipeline":{"name":"inner","ignore_failure":true}}"#.to_owned(),
                set("after"),
            ]),
        ),
        ("inner", &failing),
        (
            "own_handler",
            &format!(
                r#"{{"processors":[{{"fail":{{"message":"x"}}}}],"on_failure":[{}]}}"#,
                set("own")
            ),
        ),
        ("calls_own_handler", &def(&[call("own_handler")])),
    ]);
    assert_eq!(run(&stored, "outer", "{}").unwrap_err(), "boom");
    assert_eq!(run(&stored, "handled", "{}").unwrap(), r#"{"caught":1}"#);
    assert_eq!(run(&stored, "ignored", "{}").unwrap(), r#"{"after":1}"#);
    // The called pipeline's own on_failure runs and the caller carries on.
    assert_eq!(
        run(&stored, "calls_own_handler", "{}").unwrap(),
        r#"{"own":1}"#
    );
}

// AC-6
#[test]
fn a_definition_the_server_refuses_is_refused() {
    assert!(
        refused(r#"{"pipeline":{}}"#)
            .contains("[name] required property is missing for processor [pipeline]")
    );
    assert!(refused(r#"{"pipeline":{"name":""}}"#).contains("[name] required property is missing"));
    assert!(refused(r#"{"pipeline":{"name":"{{p}}"}}"#).contains("does not support templates"));
    assert!(refused(r#"{"pipeline":{"name":"a","bogus":1}}"#).contains("bogus"));
}
