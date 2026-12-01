//! docs/specs/ml-commons slice 3c-2b: a `QUESTION_ANSWERING` TorchScript model runs in a
//! worker process and answers `_predict` with the sentences it highlights.

use crate::support;

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use oss_blob::{BlobStore, Emulator};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::ml_route::{Local, MlService, Torch, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

const BUF: usize = 1 << 16;
const ML: &str = "/_plugins/_ml";
const CONTEXT: &str = "The sky is blue. Apples are red.";

struct Rig {
    server: Server,
    models: MemoryBudget,
}

fn rig(torch: Option<Torch>) -> Rig {
    let models = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::Models, 512 << 20)
            .expect("fits"),
    );
    let mut local = Local::new(&models, None);
    if let Some(torch) = torch {
        local = local.with_torch(torch);
    }
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = MlService::new(&blobs, "", BUF)
        .with_node_id("node-a")
        .with_local(local);
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, models }
}

fn send(r: &Rig, path: &str, body: &[u8]) -> support::Reply {
    support::request(
        r.server.local_addr(),
        "POST",
        &format!("{ML}/{path}"),
        Some(body),
    )
}

fn json_of(reply: &support::Reply) -> Value {
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_str(&reply.text()).unwrap()
}

fn zip() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/ml-torch/tiny-highlighter.zip");
    let mut bytes = Vec::new();
    std::io::copy(&mut std::fs::File::open(path).expect("fixture"), &mut bytes).expect("reads");
    bytes
}

/// Registers the highlighter file as two chunks; returns its id and size.
fn registered(r: &Rig, config: Value) -> (String, usize) {
    let zip = zip();
    let body = json!({"name": "qa", "function_name": "QUESTION_ANSWERING", "total_chunks": 2,
                      "model_format": "TORCH_SCRIPT", "version": "1", "model_config": config});
    let out = json_of(&send(r, "models/meta", body.to_string().as_bytes()));
    let id = out["model_id"].as_str().unwrap().to_owned();
    let (first, last) = zip.split_at(zip.len() / 2);
    for (n, part) in [first, last].iter().enumerate() {
        json_of(&send(r, &format!("models/{id}/upload_chunk/{n}"), part));
    }
    (id, zip.len())
}

fn highlighter_config() -> Value {
    json!({"model_type": "sentence_highlighting", "framework_type": "sentence_transformers"})
}

fn ask(r: &Rig, id: &str, body: &Value) -> support::Reply {
    send(
        r,
        &format!("models/{id}/_predict"),
        body.to_string().as_bytes(),
    )
}

fn highlights(reply: &support::Reply) -> Vec<Value> {
    let out = json_of(reply);
    let tensor = &out["inference_results"][0]["output"][0];
    assert_eq!(tensor["name"], "highlights", "{out}");
    tensor["dataAsMap"]["highlights"]
        .as_array()
        .unwrap()
        .clone()
}

/// A worker that is a shell script answering with the canned frames of "sentence 1".
fn fake_worker() -> &'static PathBuf {
    static FAKE: OnceLock<PathBuf> = OnceLock::new();
    FAKE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("oss-fake-worker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("worker");
        let hello = r"\000\000\000\005\201\000\000\000\001";
        let ok = r"\000\000\000\001\202";
        let out = r"\000\000\000\042\204\000\000\000\001\000\000\000\000\000\000\000\000\000\000\000\001\000\000\000\001\000\000\000\000\001\000\000\000\000\000\000\000\001";
        std::fs::write(
            &path,
            format!("#!/bin/sh\nprintf '{hello}{ok}'\nwhile :; do printf '{out}'; sleep 1; done\n"),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    })
}

fn fake() -> Torch {
    Torch {
        worker: fake_worker().clone(),
        libtorch: None,
    }
}

#[test]
fn a_deployed_highlighter_answers_with_the_sentences_its_worker_names_and_is_charged() {
    let r = rig(Some(fake()));
    let (id, bytes) = registered(&r, highlighter_config());
    json_of(&send(&r, &format!("models/{id}/_deploy"), b""));
    assert_eq!(r.models.in_use(Pool::Models), bytes * 2 + (256 << 20));
    let hits = highlights(&ask(
        &r,
        &id,
        &json!({"question": "what colour ?", "context": CONTEXT}),
    ));
    assert_eq!(
        hits,
        [json!({"text": "Apples are red.", "position": 1, "start": 17, "end": 32})]
    );
    assert_eq!(ask(&r, &id, &json!({"context": CONTEXT})).status, 400);
    assert_eq!(ask(&r, &id, &json!({"question": "what ?"})).status, 400);
    assert_eq!(
        ask(&r, &id, &json!({"question": "", "context": CONTEXT})).status,
        400
    );
    assert_eq!(
        ask(&r, &id, &json!({"question": [1], "context": CONTEXT})).status,
        500
    );
    json_of(&send(&r, &format!("models/{id}/_undeploy"), b""));
    assert_eq!(r.models.in_use(Pool::Models), 0);
}

#[test]
fn a_node_with_no_worker_or_a_model_of_another_type_refuses_to_deploy_it() {
    let r = rig(None);
    let body = json!({"name": "qa", "function_name": "QUESTION_ANSWERING", "total_chunks": 1,
                      "model_format": "TORCH_SCRIPT", "version": "1"});
    assert_eq!(
        send(&r, "models/meta", body.to_string().as_bytes()).status,
        400
    );

    let r = rig(Some(fake()));
    let (id, _) = registered(&r, json!({"model_type": "bert"}));
    let reply = send(&r, &format!("models/{id}/_deploy"), b"");
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply.text().contains("sentence_highlighting"),
        "{}",
        reply.text()
    );
    assert_eq!(r.models.in_use(Pool::Models), 0);
}

#[test]
fn a_worker_that_will_not_start_fails_the_deploy_and_returns_the_charge() {
    let r = rig(Some(Torch {
        worker: PathBuf::from("/nonexistent/worker"),
        libtorch: None,
    }));
    let (id, _) = registered(&r, highlighter_config());
    let reply = send(&r, &format!("models/{id}/_deploy"), b"");
    assert_eq!(reply.status, 500, "{}", reply.text());
    assert!(reply.text().contains("would not start"), "{}", reply.text());
    assert_eq!(r.models.in_use(Pool::Models), 0);
}

/// The real worker and libtorch, or a printed reason to skip.
fn real() -> Option<Torch> {
    let worker = std::env::var_os("OSS_ML_TORCH_WORKER").map(PathBuf::from);
    if worker.is_none() {
        eprintln!("OSS_ML_TORCH_WORKER is not set: skipping the TorchScript model test");
    }
    Some(Torch {
        worker: worker?,
        libtorch: std::env::var_os("OSS_ML_LIBTORCH_PATH").map(PathBuf::from),
    })
}

#[test]
fn the_real_worker_and_the_tiny_highlighter_name_the_sentence_that_shares_a_word() {
    let Some(torch) = real() else { return };
    let r = rig(Some(torch));
    let (id, _) = registered(&r, highlighter_config());
    json_of(&send(&r, &format!("models/{id}/_deploy"), b""));
    let context = "The sky is blue. Grass is green. Apples are red.";
    // lucene-ml tags each token with the sentence of its word as the tokenizer numbers
    // words; this fixture tokenizer splits at punctuation, so only the first sentences'
    // tokens line up and the question names a word of the first.
    let hits = highlights(&ask(
        &r,
        &id,
        &json!({"question": "sky ?", "context": context}),
    ));
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["position"], 0);
    assert_eq!(hits[0]["text"], "The sky is blue.");
    assert_eq!(
        (hits[0]["start"].as_u64(), hits[0]["end"].as_u64()),
        (Some(0), Some(16))
    );
}
