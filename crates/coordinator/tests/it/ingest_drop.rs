//! docs/specs/ingest-drop: the `drop` processor.

use std::collections::HashMap;
use std::sync::Arc;

use oss_coordinator::ingest::{DROPPED, Pipeline, Pipelines};

struct Stored(HashMap<String, Arc<Pipeline>>);

impl Pipelines for Stored {
    fn get(&self, name: &str) -> Option<Result<Arc<Pipeline>, String>> {
        self.0.get(name).cloned().map(Ok)
    }
}

fn stored(defs: &[(&str, &str)]) -> Stored {
    Stored(
        defs.iter()
            .map(|(id, def)| {
                (
                    (*id).to_owned(),
                    Arc::new(Pipeline::compile(def.as_bytes()).expect("compiles")),
                )
            })
            .collect(),
    )
}

fn run(stored: &Stored, own: &str, source: &str) -> Result<String, String> {
    stored
        .get(own)
        .expect("stored")
        .expect("ok")
        .run_in(source.as_bytes(), None, stored, own)
        .map(|b| String::from_utf8(b).expect("utf8"))
}

#[test]
fn a_dropped_document_ends_the_run_with_no_later_processor_and_no_on_failure() {
    let s = stored(&[(
        "p",
        r#"{"processors":[{"set":{"field":"a","value":1}},{"drop":{}},{"fail":{"message":"never"}}],"on_failure":[{"set":{"field":"failed","value":true}}]}"#,
    )]);
    assert_eq!(run(&s, "p", "{}").unwrap_err(), DROPPED);
    // the same through the plain entry point
    let p = Pipeline::compile(br#"{"processors":[{"drop":{}}]}"#).unwrap();
    assert_eq!(p.run(b"{}").unwrap_err(), DROPPED);
}

#[test]
fn a_drop_in_a_called_pipeline_or_a_handler_or_a_foreach_drops_the_document() {
    let s = stored(&[
        ("inner", r#"{"processors":[{"drop":{}}]}"#),
        (
            "outer",
            r#"{"processors":[{"pipeline":{"name":"inner"}},{"set":{"field":"after","value":1}}]}"#,
        ),
        (
            "handled",
            r#"{"processors":[{"fail":{"message":"x","on_failure":[{"drop":{}}]}},{"set":{"field":"after","value":1}}]}"#,
        ),
        (
            "each",
            r#"{"processors":[{"foreach":{"field":"xs","processor":{"drop":{}}}},{"set":{"field":"after","value":1}}]}"#,
        ),
        (
            "kept",
            r#"{"processors":[{"foreach":{"field":"xs","processor":{"uppercase":{"field":"_ingest._value"}}}},{"set":{"field":"after","value":1}}]}"#,
        ),
    ]);
    assert_eq!(run(&s, "outer", "{}").unwrap_err(), DROPPED);
    assert_eq!(run(&s, "handled", "{}").unwrap_err(), DROPPED);
    assert_eq!(run(&s, "each", r#"{"xs":["a","b"]}"#).unwrap_err(), DROPPED);
    // control: without a drop the run goes on and the document is kept
    assert_eq!(
        run(&s, "kept", r#"{"xs":["a"]}"#).unwrap(),
        r#"{"xs":["A"],"after":1}"#
    );
}

#[test]
fn drop_takes_no_option_but_the_common_ones() {
    assert!(
        Pipeline::compile(br#"{"processors":[{"drop":{"field":"x"}}]}"#)
            .unwrap_err()
            .contains("does not support the option [field]")
    );
    // ignore_failure and tag are the common options every processor takes
    assert!(
        Pipeline::compile(
            br#"{"processors":[{"drop":{"tag":"t","description":"d","ignore_failure":true}}]}"#
        )
        .is_ok()
    );
}
