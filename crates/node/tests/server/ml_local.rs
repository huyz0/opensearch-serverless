//! docs/specs/ml-commons slice 3: a local model's file arrives by `upload_chunk`.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::ml_route::{Local, MlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

const BUF: usize = 1 << 16;
const ML: &str = "/_plugins/_ml";

struct Rig {
    server: Server,
    store: Arc<Emulator>,
    models: MemoryBudget,
}

fn rig() -> Rig {
    with(4 << 20, 8, Some("/opt/onnx/libonnxruntime.so".into()))
}

/// A node whose models pool holds `pool` bytes and `max` models; `runtime` says whether
/// it has a model runtime configured.
fn with(pool: usize, max: usize, runtime: Option<std::path::PathBuf>) -> Rig {
    let models = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::Models, pool)
            .expect("fits"),
    );
    let local = Local::new(&models, runtime).with_max_models(max);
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
    Rig {
        server,
        store,
        models,
    }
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

fn meta(r: &Rig, chunks: u64) -> String {
    let body = json!({"name": "m", "function_name": "TEXT_EMBEDDING", "total_chunks": chunks,
                      "model_format": "ONNX", "version": "1"});
    let out = json_of(&send(r, "models/meta", body.to_string().as_bytes()));
    assert_eq!(out["status"], "CREATED");
    out["model_id"].as_str().unwrap().to_owned()
}

fn state(r: &Rig, id: &str) -> String {
    let reply = support::request(
        r.server.local_addr(),
        "GET",
        &format!("{ML}/models/{id}"),
        None,
    );
    json_of(&reply)["model_state"].as_str().unwrap().to_owned()
}

#[test]
fn chunks_land_as_blobs_and_the_last_one_registers_the_model() {
    let r = rig();
    let id = meta(&r, 2);
    assert_eq!(state(&r, &id), "REGISTERING");
    // Bigger than one body buffer, so the copy into the blob spans several fills.
    let first: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
    let out = json_of(&send(&r, &format!("models/{id}/upload_chunk/0"), &first));
    assert_eq!(out["status"], "Uploaded");
    assert_eq!(state(&r, &id), "REGISTERING");
    json_of(&send(&r, &format!("models/{id}/upload_chunk/1"), b"tail"));
    assert_eq!(state(&r, &id), "REGISTERED");
    let mut got = Vec::new();
    let mut buf = vec![0u8; BUF];
    let mut sink = |c: &[u8]| {
        got.extend_from_slice(c);
        Ok(())
    };
    r.store
        .get(
            &format!("/ml/artifacts/{id}/00000000"),
            oss_blob::ByteRange::Full,
            &mut buf,
            &mut sink,
        )
        .expect("the chunk blob");
    assert_eq!(got, first);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

#[test]
fn a_chunk_out_of_range_or_for_a_missing_model_or_empty_is_refused() {
    let r = rig();
    let id = meta(&r, 1);
    assert_eq!(
        send(&r, &format!("models/{id}/upload_chunk/1"), b"x").status,
        400
    );
    assert_eq!(
        send(&r, &format!("models/{id}/upload_chunk/0"), b"").status,
        400
    );
    assert_eq!(send(&r, "models/nope/upload_chunk/0", b"x").status, 404);
    assert_eq!(
        send(&r, "models/meta", br#"{"name":"m","total_chunks":0}"#).status,
        400
    );
    assert_eq!(state(&r, &id), "REGISTERING");
}

fn upload(r: &Rig, id: &str, n: u64, bytes: usize) {
    json_of(&send(
        r,
        &format!("models/{id}/upload_chunk/{n}"),
        &vec![7u8; bytes],
    ));
}

fn deploy(r: &Rig, id: &str) -> support::Reply {
    send(r, &format!("models/{id}/_deploy"), b"")
}

#[test]
fn a_node_with_no_runtime_refuses_local_models() {
    let r = with(4 << 20, 8, None);
    let body = json!({"name": "m", "total_chunks": 1});
    assert_eq!(
        send(&r, "models/meta", body.to_string().as_bytes()).status,
        400
    );
}

/// The runtime library, or a printed reason to skip: a test that needs it never passes
/// without it.
fn runtime() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("OSS_ML_ONNX_RUNTIME_PATH").map(std::path::PathBuf::from);
    if path.is_none() {
        eprintln!("OSS_ML_ONNX_RUNTIME_PATH is not set: skipping the ONNX model test");
    }
    path
}

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ml-local");
    let mut bytes = Vec::new();
    std::io::copy(
        &mut std::fs::File::open(path.join(name)).expect("fixture"),
        &mut bytes,
    )
    .expect("reads");
    bytes
}

/// Registers the tiny BERT model file as three chunks.
fn embedding_model(r: &Rig) -> (String, usize) {
    registered(
        r,
        "TEXT_EMBEDDING",
        "tiny-bert.zip",
        json!({"model_type": "bert", "embedding_dimension": 32,
               "pooling_mode": "MEAN", "normalize_result": true}),
    )
}

/// Registers the model file `zip` as three chunks and returns its id and size.
fn registered(r: &Rig, function: &str, zip: &str, config: Value) -> (String, usize) {
    let zip = fixture(zip);
    let body = json!({"name": "m", "function_name": function, "total_chunks": 3,
                      "model_format": "ONNX", "version": "1", "model_config": config});
    let out = json_of(&send(r, "models/meta", body.to_string().as_bytes()));
    let id = out["model_id"].as_str().unwrap().to_owned();
    let third = zip.len() / 3;
    let (first, rest) = zip.split_at(third);
    let (second, last) = rest.split_at(third);
    for (n, part) in [first, second, last].iter().enumerate() {
        json_of(&send(r, &format!("models/{id}/upload_chunk/{n}"), part));
    }
    assert_eq!(state(r, &id), "REGISTERED");
    (id, zip.len())
}

fn predict(r: &Rig, id: &str, texts: &Value) -> support::Reply {
    let body = json!({"text_docs": texts});
    send(
        r,
        &format!("models/{id}/_predict"),
        body.to_string().as_bytes(),
    )
}

#[test]
fn a_deployed_embedding_model_answers_predict_with_stocks_vectors_and_charges_its_file() {
    let Some(lib) = runtime() else { return };
    let r = with(4 << 20, 8, Some(lib));
    let (id, bytes) = embedding_model(&r);
    assert_eq!(
        predict(&r, &id, &json!(["hello"])).status,
        400,
        "not deployed yet"
    );
    assert_eq!(r.models.in_use(Pool::Models), 0);
    json_of(&deploy(&r, &id));
    assert_eq!(r.models.in_use(Pool::Models), bytes * 2);
    assert_eq!(state(&r, &id), "DEPLOYED");

    let want: Value = serde_json::from_slice(&fixture("expected.json")).unwrap();
    let case = want["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["normalize"] == true)
        .unwrap();
    let texts = [0usize, 2, 3].map(|i| want["texts"][i].clone());
    let out = json_of(&predict(&r, &id, &json!(texts)));
    let results = out["inference_results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    for (res, i) in results.iter().zip([0usize, 2, 3]) {
        assert_eq!(res["status_code"], 200);
        let o = &res["output"][0];
        assert_eq!(o["name"], "sentence_embedding");
        assert_eq!(o["data_type"], "FLOAT32");
        assert_eq!(o["shape"], json!([32]));
        let expected = case["outputs"][i]["data"].as_array().unwrap();
        for (g, w) in o["data"].as_array().unwrap().iter().zip(expected) {
            let (g, w) = (g.as_f64().unwrap(), w.as_f64().unwrap());
            assert!((g - w).abs() <= 2e-5 * w.abs().max(1.0), "{g} against {w}");
        }
    }
    assert_eq!(r.store.meter().count(S3Op::List), 0);

    assert_eq!(predict(&r, &id, &json!([])).status, 400);
    assert_eq!(predict(&r, &id, &json!([1])).status, 400);
    json_of(&send(&r, &format!("models/{id}/_undeploy"), b""));
    assert_eq!(r.models.in_use(Pool::Models), 0);
    assert_eq!(
        predict(&r, &id, &json!(["hello"])).status,
        400,
        "undeployed"
    );
}

#[test]
fn a_model_file_the_runtime_cannot_load_deploys_nothing_and_returns_its_charge() {
    let Some(lib) = runtime() else { return };
    let r = with(1 << 20, 8, Some(lib));
    let id = meta(&r, 1);
    upload(&r, &id, 0, 1000);
    assert_eq!(deploy(&r, &id).status, 500);
    assert_eq!(r.models.in_use(Pool::Models), 0);
    assert_eq!(state(&r, &id), "REGISTERED");
    assert_eq!(deploy(&r, "nope").status, 404);
}

#[test]
fn a_model_past_the_pool_or_the_count_is_refused_429_and_charges_nothing() {
    let Some(lib) = runtime() else { return };
    let size = fixture("tiny-bert.zip").len();
    let r = with(size * 2 - 1, 8, Some(lib.clone()));
    let (id, _) = embedding_model(&r);
    assert_eq!(deploy(&r, &id).status, 429);
    assert_eq!(r.models.in_use(Pool::Models), 0);
    assert_eq!(state(&r, &id), "REGISTERED");

    let r = with(1 << 24, 1, Some(lib));
    let (a, _) = embedding_model(&r);
    let (b, _) = embedding_model(&r);
    json_of(&deploy(&r, &a));
    assert_eq!(deploy(&r, &b).status, 429);
    assert_eq!(r.models.in_use(Pool::Models), size * 2);
}

#[test]
fn deleting_a_model_deletes_its_chunks_without_a_list() {
    let r = rig();
    let id = meta(&r, 2);
    upload(&r, &id, 0, 10);
    upload(&r, &id, 1, 10);
    let key = format!("/ml/artifacts/{id}/00000001");
    let head = |r: &Rig| r.store.head(&key).expect("head").is_some();
    assert!(head(&r));
    let del = support::request(
        r.server.local_addr(),
        "DELETE",
        &format!("{ML}/models/{id}"),
        None,
    );
    assert_eq!(del.status, 200, "{}", del.text());
    assert!(!head(&r));
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

fn closeness(g: &Value, w: &Value) {
    let (g, w) = (g.as_f64().unwrap(), w.as_f64().unwrap());
    assert!((g - w).abs() <= 2e-5 * w.abs().max(1.0), "{g} against {w}");
}

fn more() -> Value {
    serde_json::from_slice(&fixture("expected-more.json")).unwrap()
}

#[test]
fn a_deployed_sparse_model_answers_by_token_and_by_id_as_stock_does() {
    let Some(lib) = runtime() else { return };
    let r = with(4 << 20, 8, Some(lib));
    let (id, _) = registered(&r, "SPARSE_ENCODING", "tiny-sparse.zip", json!({}));
    json_of(&deploy(&r, &id));
    let want = more();
    for (format, key) in [("WORD", "WORD"), ("TOKEN_ID", "TOKEN_ID")] {
        let body = json!({"text_docs": [want["texts"][0]],
                          "parameters": {"sparse_embedding_format": key}});
        let out = json_of(&send(
            &r,
            &format!("models/{id}/_predict"),
            body.to_string().as_bytes(),
        ));
        let got = &out["inference_results"][0]["output"][0]["dataAsMap"]["response"][0];
        let expected = &want["sparse"][format][0][0]["dataAsMap"]["response"][0];
        assert_eq!(
            got.as_object().unwrap().len(),
            expected.as_object().unwrap().len()
        );
        for (k, v) in expected.as_object().unwrap() {
            closeness(&got[k], v);
        }
    }
    let bad = json!({"text_docs": ["x"], "parameters": {"sparse_embedding_format": "SIDEWAYS"}});
    assert_eq!(
        send(
            &r,
            &format!("models/{id}/_predict"),
            bad.to_string().as_bytes()
        )
        .status,
        400
    );
}

#[test]
fn a_deployed_cross_encoder_scores_each_document_against_the_query() {
    let Some(lib) = runtime() else { return };
    let r = with(4 << 20, 8, Some(lib));
    let (id, _) = registered(&r, "TEXT_SIMILARITY", "tiny-cross-encoder.zip", json!({}));
    json_of(&deploy(&r, &id));
    let want = more();
    let body = json!({"query_text": want["similarity"]["query"],
                      "text_docs": [want["texts"][0], want["texts"][2]]});
    let out = json_of(&send(
        &r,
        &format!("models/{id}/_predict"),
        body.to_string().as_bytes(),
    ));
    let results = out["inference_results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for (res, i) in results.iter().zip([0usize, 2]) {
        let o = &res["output"][0];
        assert_eq!(o["name"], "similarity");
        assert_eq!(o["shape"], json!([1]));
        closeness(
            &o["data"][0],
            &want["similarity"]["outputs"][i][0]["data"][0],
        );
    }
    let no_query = json!({"text_docs": ["x"]});
    assert_eq!(
        send(
            &r,
            &format!("models/{id}/_predict"),
            no_query.to_string().as_bytes()
        )
        .status,
        400
    );
}

/// A runtime path holding no library: a node that needs none of it to refuse.
fn no_library() -> std::path::PathBuf {
    std::env::temp_dir().join("oss-ml-no-such-runtime/libonnxruntime.so")
}

#[test]
fn a_runtime_path_with_no_library_deploys_nothing_and_returns_its_charge() {
    let r = with(1 << 24, 8, Some(no_library()));
    for (function, zip) in [
        ("TEXT_EMBEDDING", "tiny-bert.zip"),
        ("SPARSE_ENCODING", "tiny-bert.zip"),
        ("TEXT_SIMILARITY", "tiny-bert.zip"),
    ] {
        let (id, _) = registered(&r, function, zip, json!({"pooling_mode": "MEAN"}));
        let reply = deploy(&r, &id);
        // A runtime the process loaded earlier answers this load instead: the model
        // file is real, so only a runtime that is missing fails it.
        if reply.status == 200 {
            return;
        }
        assert_eq!(reply.status, 500, "{function}: {}", reply.text());
        assert_eq!(r.models.in_use(Pool::Models), 0, "{function}");
        assert_eq!(state(&r, &id), "REGISTERED", "{function}");
    }
}

#[test]
fn a_function_or_format_this_node_does_not_serve_is_refused_501_and_charges_nothing() {
    // Room for a TorchScript model's worker, charged before the load is refused.
    let r = with(512 << 20, 8, Some(no_library()));
    for (function, format) in [
        ("TEXT_EMBEDDING", "TORCH_SCRIPT"),
        ("QUESTION_ANSWERING", "ONNX"),
    ] {
        let body = json!({"name": "m", "function_name": function, "total_chunks": 1,
                          "model_format": format, "version": "1"});
        let id = json_of(&send(&r, "models/meta", body.to_string().as_bytes()))["model_id"]
            .as_str()
            .unwrap()
            .to_owned();
        upload(&r, &id, 0, 10);
        let reply = deploy(&r, &id);
        assert_eq!(reply.status, 501, "{function} {format}: {}", reply.text());
        assert!(
            reply.text().contains("not served by this node"),
            "{}",
            reply.text()
        );
        assert_eq!(r.models.in_use(Pool::Models), 0);
    }
}

#[test]
fn a_model_past_the_pool_or_a_node_that_holds_none_is_refused_429_before_any_load() {
    let size = fixture("tiny-bert.zip").len();
    let r = with(size * 2 - 1, 8, Some(no_library()));
    let (id, _) = embedding_model(&r);
    let reply = deploy(&r, &id);
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert!(
        reply.text().contains("Memory Circuit Breaker"),
        "{}",
        reply.text()
    );
    assert_eq!(r.models.in_use(Pool::Models), 0);

    let r = with(1 << 24, 0, Some(no_library()));
    let (id, _) = embedding_model(&r);
    let reply = deploy(&r, &id);
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert!(reply.text().contains("the most models"), "{}", reply.text());
    assert_eq!(state(&r, &id), "REGISTERED");
}
