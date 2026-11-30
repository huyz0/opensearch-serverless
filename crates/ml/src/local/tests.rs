use super::*;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ml-local")
}

/// The runtime library, or a printed reason to skip: a test that needs it never passes
/// without it.
fn runtime() -> Option<PathBuf> {
    let path = std::env::var_os("OSS_ML_ONNX_RUNTIME_PATH").map(PathBuf::from);
    if path.is_none() {
        eprintln!("OSS_ML_ONNX_RUNTIME_PATH is not set: skipping the ONNX model test");
    }
    path
}

#[test]
fn an_embedding_matches_stocks_vectors_within_the_tolerance() {
    let Some(lib) = runtime() else { return };
    init_runtime(&lib).expect("runtime");
    let work = tempdir("embed");
    let config = EmbeddingConfig::new("bert", "MEAN", true).expect("config");
    let model = load_embedding(&fixtures().join("tiny-bert.zip"), &work, &config).expect("loads");
    let expected: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(fixtures().join("expected.json")).unwrap())
            .unwrap();
    let texts: Vec<String> = expected["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_owned())
        .collect();
    let case = expected["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["normalize"] == true)
        .expect("a normalized case");
    let mut compared = 0;
    for (text, want) in texts.iter().zip(case["outputs"].as_array().unwrap()) {
        let got = model.embed(std::slice::from_ref(text));
        if want.get("error").is_some() {
            assert!(got.is_err(), "{text:?}: stock refused it");
            continue;
        }
        let out = got.expect("embeds").remove(0);
        let want: Vec<f64> = want["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(out.data.len(), want.len());
        for (g, w) in out.data.iter().zip(want) {
            let g = f64::from(*g);
            assert!((g - w).abs() <= 2e-5 * w.abs().max(1.0), "{g} against {w}");
        }
        compared += 1;
    }
    assert!(compared >= 3, "only {compared} vectors compared");
    assert!(
        !work.join("model.onnx").exists(),
        "the extracted model is removed after loading"
    );
}

fn more() -> serde_json::Value {
    serde_json::from_reader(std::fs::File::open(fixtures().join("expected-more.json")).unwrap())
        .unwrap()
}

fn texts_of(v: &serde_json::Value) -> Vec<String> {
    v["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn sparse_vectors_match_stock_by_token_and_by_id() {
    let Some(lib) = runtime() else { return };
    init_runtime(&lib).expect("runtime");
    let work = tempdir("sparse");
    let model = load_sparse(&fixtures().join("tiny-sparse.zip"), &work).expect("loads");
    let expected = more();
    let mut compared = 0;
    for (format, by_id) in [("WORD", false), ("TOKEN_ID", true)] {
        for (text, want) in texts_of(&expected)
            .iter()
            .zip(expected["sparse"][format].as_array().unwrap())
        {
            let got = model.encode(text, by_id);
            if want.get("error").is_some() {
                assert!(got.is_err(), "{format} {text:?}: stock refused it");
                continue;
            }
            let got = got.expect("encodes");
            let want = want.as_array().unwrap();
            assert_eq!(got.len(), want.len());
            for (g, w) in got.iter().zip(want) {
                let w = w["dataAsMap"]["response"][0].as_object().unwrap();
                assert_eq!(g.weights.len(), w.len(), "{format} {text:?}");
                for (key, weight) in &g.weights {
                    let v = w[key].as_f64().unwrap();
                    let g = f64::from(*weight);
                    assert!(
                        (g - v).abs() <= 2e-5 * v.abs().max(1.0),
                        "{key}: {g} against {v}"
                    );
                }
                compared += 1;
            }
        }
    }
    assert!(compared >= 6, "only {compared} vectors compared");
}

#[test]
fn cross_encoder_scores_match_stock() {
    let Some(lib) = runtime() else { return };
    init_runtime(&lib).expect("runtime");
    let work = tempdir("similarity");
    let model = load_similarity(&fixtures().join("tiny-cross-encoder.zip"), &work).expect("loads");
    let expected = more();
    let query = expected["similarity"]["query"].as_str().unwrap();
    let mut compared = 0;
    for (text, want) in texts_of(&expected)
        .iter()
        .zip(expected["similarity"]["outputs"].as_array().unwrap())
    {
        let got = model.score(query, text).expect("scores");
        let want = want.as_array().unwrap();
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            for (g, w) in g.data.iter().zip(w["data"].as_array().unwrap()) {
                let (g, w) = (f64::from(*g), w.as_f64().unwrap());
                assert!((g - w).abs() <= 2e-5 * w.abs().max(1.0), "{g} against {w}");
            }
            compared += 1;
        }
    }
    assert!(compared >= 5);
}

#[test]
fn a_file_with_no_model_or_no_tokenizer_or_not_a_zip_is_refused() {
    let Some(lib) = runtime() else { return };
    init_runtime(&lib).expect("runtime");
    let config = EmbeddingConfig::new("bert", "MEAN", false).expect("config");
    let work = tempdir("refuse");
    let junk = work.join("junk.zip");
    std::fs::write(&junk, b"not a zip").unwrap();
    assert!(load_embedding(&junk, &work, &config).is_err());
    assert!(EmbeddingConfig::new("bert", "SIDEWAYS", false).is_err());
}

fn tempdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oss-ml-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
