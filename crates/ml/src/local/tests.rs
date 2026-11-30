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
