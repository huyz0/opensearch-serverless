//! The request checks and answer shapes of a local `_predict` that need no
//! loaded model.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use serde_json::{Map, Value, json};

use super::{MAX_TEXTS, failed, format_by_id, tensor_json, texts_of};

fn body(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!("an object"),
    }
}

fn reason(e: &oss_rest::RestError) -> String {
    // ALLOC: test data.
    format!("{e:?}")
}

#[test]
fn text_docs_are_one_to_the_most_strings() {
    let texts = texts_of(&body(json!({"text_docs": ["a", "b"]}))).expect("two texts");
    assert_eq!(texts, ["a", "b"]);
    let most: Vec<Value> = (0..MAX_TEXTS).map(|_| json!("t")).collect();
    assert_eq!(
        texts_of(&body(json!({"text_docs": most})))
            .expect("at the bound")
            .len(),
        MAX_TEXTS
    );
}

#[test]
fn text_docs_missing_empty_too_many_or_not_strings_are_refused() {
    let too_many: Vec<Value> = (0..=MAX_TEXTS).map(|_| json!("t")).collect();
    for v in [
        json!({}),
        json!({"text_docs": []}),
        json!({"text_docs": "a"}),
        json!({"text_docs": too_many}),
    ] {
        let e = texts_of(&body(v)).expect_err("refused");
        assert!(
            reason(&e).contains("must be a list of 1 to 128 texts"),
            "{e:?}"
        );
    }
    let e = texts_of(&body(json!({"text_docs": ["a", 1]}))).expect_err("refused");
    assert!(reason(&e).contains("must hold only strings"), "{e:?}");
}

#[test]
fn a_tensor_prints_as_stock_prints_it() {
    assert_eq!(
        tensor_json("similarity", &[1], &[0.5]),
        r#"{"name":"similarity","data_type":"FLOAT32","shape":[1],"data":[0.5]}"#
    );
    let printed: Value =
        serde_json::from_str(&tensor_json("sentence_embedding", &[2], &[1.0, -0.25]))
            .expect("json");
    assert_eq!(printed["shape"], json!([2]));
    assert_eq!(printed["data"], json!([1.0, -0.25]));
}

#[test]
fn the_sparse_format_is_word_by_default_or_token_id() {
    assert!(!format_by_id(&body(json!({}))).expect("default"));
    let of = |f: &str| body(json!({"parameters": {"sparse_embedding_format": f}}));
    assert!(!format_by_id(&of("word")).expect("word"));
    assert!(format_by_id(&of("token_id")).expect("token id"));
    let e = format_by_id(&of("bits")).expect_err("refused");
    assert!(
        reason(&e).contains("unsupported sparse_embedding_format BITS"),
        "{e:?}"
    );
}

#[test]
fn a_failed_inference_names_the_function() {
    let e = failed("TEXT_EMBEDDING", "out of memory");
    let printed = reason(&e);
    assert!(
        printed.contains("Failed to inference TEXT_EMBEDDING model: out of memory"),
        "{printed}"
    );
    assert!(printed.contains("status_exception"), "{printed}");
}
