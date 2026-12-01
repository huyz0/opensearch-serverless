//! The worker over the real libtorch and the tiny highlighter in `fixtures/ml-torch`: the
//! tests need libtorch on the loader path, which is why this crate has its own CI job.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Stdio};

#[path = "../../../crates/ml/src/torch_proto.rs"]
#[allow(dead_code, missing_docs, clippy::unwrap_used, clippy::expect_used)]
mod proto;

use proto::{Data, Request, Response};

fn model_path() -> String {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("../../fixtures/ml-torch/model.pt");
    p.to_string_lossy().into_owned()
}

fn worker() -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_oss-torch-worker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the worker starts")
}

fn ask(child: &mut std::process::Child, request: &Request) -> Response {
    let stdin = child.stdin.as_mut().expect("stdin");
    proto::write_request(stdin, request).expect("writes");
    proto::read_response(child.stdout.as_mut().expect("stdout")).expect("reads")
}

/// The inputs for "red ?" against "The sky is blue. Grass is green. Apples are red.", tagged
/// as `lucene-ml` tags them: -100 outside the context, the sentence index inside it.
fn inputs() -> Vec<(String, Vec<i64>)> {
    // [CLS] red ? [SEP] the sky is blue . grass is green . apples are red . [SEP]
    let ids = vec![2, 12, 31, 3, 4, 5, 6, 7, 29, 8, 6, 9, 29, 10, 11, 12, 29, 3];
    let mask = vec![1; ids.len()];
    let types = vec![0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
    let tags = vec![
        -100, -100, -100, -100, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, -100,
    ];
    vec![
        ("input_ids".into(), ids),
        ("attention_mask".into(), mask),
        ("token_type_ids".into(), types),
        ("sentence_ids".into(), tags),
    ]
}

#[test]
fn the_worker_loads_the_highlighter_and_answers_the_relevant_sentence() {
    let mut child = worker();
    assert_eq!(
        ask(&mut child, &Request::Hello(proto::VERSION)),
        Response::Hello(proto::VERSION)
    );
    assert_eq!(ask(&mut child, &Request::Load(model_path())), Response::Ok);
    match ask(&mut child, &Request::Forward(inputs())) {
        Response::Outputs(outs) => {
            assert_eq!(outs.len(), 1);
            assert_eq!(outs[0].group, 0);
            assert!(
                matches!(&outs[0].data, Data::I64(v) if v == &[2]),
                "{:?}",
                outs[0]
            );
        }
        other => panic!("{other:?}"),
    }
    // Closing stdin ends it, as a dying node does.
    drop(child.stdin.take());
    assert!(child.wait().expect("waits").success());
}

#[test]
fn a_missing_model_a_forward_before_a_load_and_a_bad_version_are_answered_not_fatal_or_fatal_as_documented()
 {
    let mut child = worker();
    ask(&mut child, &Request::Hello(proto::VERSION));
    assert!(
        matches!(ask(&mut child, &Request::Load("/no/such.pt".into())), Response::Err(m) if m.contains("cannot load"))
    );
    assert!(
        matches!(ask(&mut child, &Request::Forward(inputs())), Response::Err(m) if m.contains("no model"))
    );
    drop(child.stdin.take());
    assert!(child.wait().expect("waits").success());

    let mut child = worker();
    assert_eq!(
        ask(&mut child, &Request::Hello(99)),
        Response::Hello(proto::VERSION)
    );
    assert!(
        !child.wait().expect("waits").success(),
        "a version mismatch ends the worker"
    );
}
