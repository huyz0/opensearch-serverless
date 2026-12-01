use super::*;
use std::sync::{Arc, Mutex};

/// The passes a fake was asked for.
type Seen = Arc<Mutex<Vec<Vec<(String, Vec<i64>)>>>>;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ml-torch/tiny-highlighter.zip")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oss-ml-torch-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Answers every pass with the given sentence indices and keeps what it was asked.
struct Fake {
    answer: Result<Vec<i64>, String>,
    seen: Seen,
}

impl Forward for Fake {
    fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String> {
        self.seen.lock().unwrap().push(inputs.to_vec());
        self.answer.clone().map(|v| {
            vec![Out {
                name: String::new(),
                group: 0,
                shape: vec![u32::try_from(v.len()).unwrap()],
                data: Data::I64(v),
            }]
        })
    }
}

fn highlighter(answer: Result<Vec<i64>, String>) -> (Highlighter, Seen) {
    let dir = scratch("h");
    let unpacked = unpack(&fixture(), &dir).expect("unpacks");
    let seen = Arc::default();
    let fake = Fake {
        answer,
        seen: Arc::clone(&seen),
    };
    let model = Highlighter::new(
        Box::new(fake),
        &unpacked.tokenizer,
        HighlightConfig::default(),
    )
    .expect("builds");
    (model, seen)
}

#[test]
fn the_zip_gives_its_module_file_and_its_tokenizer() {
    let dir = scratch("unpack");
    let unpacked = unpack(&fixture(), &dir).expect("unpacks");
    assert_eq!(unpacked.module, dir.join("model.pt"));
    assert_eq!(std::fs::metadata(&unpacked.module).unwrap().len(), 6755);
    assert!(unpacked.tokenizer.starts_with(b"{"));
}

#[test]
fn a_zip_without_a_module_or_a_tokenizer_is_refused() {
    let onnx =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ml-local/tiny-bert.zip");
    let err = unpack(&onnx, &scratch("onnx")).unwrap_err();
    assert_eq!(err, "the model file holds no .pt module");
    let err = unpack(Path::new("/nonexistent/model.zip"), &scratch("none")).unwrap_err();
    assert!(!err.is_empty());
}

#[test]
fn the_sentences_the_module_names_are_the_highlights_with_their_offsets() {
    let (model, seen) = highlighter(Ok(vec![1]));
    let hits = model
        .highlight("what colour ?", "The sky is blue. Apples are red.")
        .expect("answers");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].position, 1);
    assert_eq!(hits[0].text, "Apples are red.");
    assert_eq!((hits[0].start, hits[0].end), (17, 32));
    let calls = seen.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let names: Vec<&str> = calls[0].iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "input_ids",
            "attention_mask",
            "token_type_ids",
            "sentence_ids"
        ]
    );
    let tagged = &calls[0][3].1;
    assert!(tagged.contains(&0) && tagged.contains(&1), "{tagged:?}");
}

#[test]
fn an_index_past_the_sentences_names_nothing() {
    let (model, _) = highlighter(Ok(vec![7, -1]));
    assert!(
        model
            .highlight("what ?", "The sky is blue.")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_failed_pass_is_the_modules_text() {
    let (model, _) = highlighter(Err("the worker stopped".into()));
    let err = model.highlight("what ?", "The sky is blue.").unwrap_err();
    assert!(err.contains("the worker stopped"), "{err}");
}

#[test]
fn a_float_output_is_read_as_indices() {
    struct Floats;
    impl Forward for Floats {
        fn forward(&self, _: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String> {
            Ok(vec![Out {
                name: "idx".into(),
                group: 1,
                shape: vec![1],
                data: Data::F32(vec![0.0]),
            }])
        }
    }
    let dir = scratch("float");
    let unpacked = unpack(&fixture(), &dir).unwrap();
    let model = Highlighter::new(
        Box::new(Floats),
        &unpacked.tokenizer,
        HighlightConfig::default(),
    )
    .unwrap();
    let hits = model.highlight("what ?", "The sky is blue.").unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn a_configuration_out_of_range_is_refused() {
    let dir = scratch("cfg");
    let unpacked = unpack(&fixture(), &dir).unwrap();
    let config = HighlightConfig {
        max_length: 0,
        ..HighlightConfig::default()
    };
    let fake = Fake {
        answer: Ok(vec![]),
        seen: Arc::default(),
    };
    assert!(Highlighter::new(Box::new(fake), &unpacked.tokenizer, config).is_err());
}
