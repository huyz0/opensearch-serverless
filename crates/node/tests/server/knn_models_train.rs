//! docs/specs/knn-plugin-api slice 3: the training routes over the model store.

use crate::knn_models::{BUF, Rig, call, json_of, put};
use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::IndexRecord;
use oss_mem::MemoryBudget;
use oss_mem::{BudgetConfig, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::knn_model_route::{KnnModelService, routes};
use oss_node::knn_train_route::{KnnTrainService, VectorSampler, routes as train_routes};
use oss_reader::knn::sample::Reservoir;
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// A shard of `rows` vectors of three floats, the same for every shard.
struct Rows(usize);

impl VectorSampler for Rows {
    fn sample(
        &self,
        index: &str,
        shard: u32,
        field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), String> {
        assert_eq!((index, shard, field), ("train", 0, "v"));
        for i in 0..self.0 {
            let c = (i % 4) as f32 * 10.0;
            reservoir.offer(&[c, c + (i % 3) as f32 * 0.01, -c]);
        }
        Ok(())
    }
}

/// `rows` vectors of `dim` floats in four tight clusters.
struct Wide {
    rows: usize,
    dim: usize,
}

impl VectorSampler for Wide {
    fn sample(
        &self,
        _index: &str,
        _shard: u32,
        _field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), String> {
        let mut v = vec![0f32; self.dim];
        for i in 0..self.rows {
            let c = (i % 4) as f32 * 10.0;
            for (j, x) in v.iter_mut().enumerate() {
                *x = c + ((i.wrapping_add(j)) % 7) as f32 * 0.01;
            }
            reservoir.offer(&v);
        }
        Ok(())
    }
}

fn rig_with_index() -> Rig {
    rig_trained_by(Rows(400), 64 << 20)
}

fn rig_trained_by(sampler: impl VectorSampler + 'static, training: usize) -> Rig {
    rig_of_dimension(sampler, training, 3)
}

fn rig_of_dimension(sampler: impl VectorSampler + 'static, training: usize, dimension: u32) -> Rig {
    rig_with_store(
        sampler,
        training,
        dimension,
        Arc::new(Emulator::new(1 << 28, 5)),
    )
}

fn rig_with_store(
    sampler: impl VectorSampler + 'static,
    training: usize,
    dimension: u32,
    store: Arc<Emulator>,
) -> Rig {
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let descriptors =
        DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).expect("ds");
    let mut record = IndexRecord::new("train", "u1", 1);
    record.mapping = Some(
        format!(
            // A percolator field beside it: the stored mapping loads whole.
            r#"{{"properties":{{"q":{{"type":"percolator"}},"v":{{"type":"knn_vector","dimension":{dimension},"method":{{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}}}}"#
        )
        .into(),
    );
    descriptors
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("create");
    let models = Arc::new(KnnModelService::new(&blobs, "", BUF));
    let config = BudgetConfig::new(1 << 30)
        .with_pool(Pool::RequestBodies, 64 << 20)
        .and_then(|c| c.with_pool(Pool::Training, training))
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let service = Arc::new(KnnTrainService::new(
        Arc::clone(&models),
        descriptors,
        BUF,
        Arc::new(sampler),
        budget.clone(),
        "n1",
    ));
    let router = routes(Router::new(), &models).expect("routes");
    let router = train_routes(router, &service).expect("train routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn ivf(index: &str, field: &str, dimension: u32) -> String {
    json!({"training_index": index, "training_field": field, "dimension": dimension,
           "method": {"name": "ivf", "engine": "faiss", "space_type": "l2",
                      "parameters": {"nlist": 4, "nprobes": 2}}})
    .to_string()
}

fn reason(reply: &support::Reply) -> String {
    json_of(reply)["error"]["reason"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn loaded_blob(r: &Rig, id: &str) -> Vec<u8> {
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let service = KnnModelService::new(&blobs, "", BUF);
    let budget = MemoryBudget::new(&support::budget_config());
    let blob = oss_node::knn_model_blob::load_blob(&service, &budget, id)
        .expect("the trained model loads")
        .expect("the model exists");
    assert_eq!(
        budget.in_use(Pool::RequestBodies),
        0,
        "read buffers released"
    );
    blob
}

#[test]
fn the_index_the_field_and_the_dimension_are_checked_with_the_recorded_messages() {
    let r = rig_with_index();
    let go = |id: &str, body: String| {
        call(
            &r,
            "POST",
            &format!("/_plugins/_knn/models/{id}/_train"),
            Some(&body),
        )
    };
    let missing_index = go("m5", ivf("nope", "v", 3));
    assert_eq!(missing_index.status, 400, "{}", missing_index.text());
    assert_eq!(
        reason(&missing_index),
        "Validation Failed: 1: Index \"nope\" does not exist.;"
    );
    let missing_field = go("m5", ivf("train", "nope", 3));
    assert_eq!(
        reason(&missing_field),
        "Validation Failed: 1: Field \"nope\" does not exist.;"
    );
    let wrong = go("m5", ivf("train", "v", 5));
    assert_eq!(
        reason(&wrong),
        "Validation Failed: 1: Field \"v\" has dimension 3, which is different from dimension specified in the training request: 5;"
    );
    let body_only = call(
        &r,
        "POST",
        "/_plugins/_knn/models/m5/_train",
        Some(r#"{"training_field":"v","dimension":3}"#),
    );
    assert_eq!(reason(&body_only), "Request did not set \"training_index.");
}

/// The model's state once it leaves `training`.
fn settled(r: &Rig, id: &str) -> Value {
    settled_within(r, id, 500)
}

/// As [`settled`], waiting up to `tries` polls of ten milliseconds.
fn settled_within(r: &Rig, id: &str, tries: u32) -> Value {
    for _ in 0..tries {
        let got = call(r, "GET", &format!("/_plugins/_knn/models/{id}"), None);
        let model = json_of(&got);
        if model["state"] != "training" {
            return model;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("model {id} is still training");
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_model_that_exists_is_refused() {
    let r = rig_with_index();
    put(&r, "m1", "created");
    let again = call(
        &r,
        "POST",
        "/_plugins/_knn/models/m1/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(again.status, 400, "{}", again.text());
    assert_eq!(
        reason(&again),
        "Validation Failed: 1: Model with id=\"m1\" already exists;"
    );
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_valid_request_stores_a_model_that_trains_to_created() {
    let r = rig_with_index();
    let sent = call(
        &r,
        "POST",
        "/_plugins/_knn/models/new/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(sent.status, 200, "{}", sent.text());
    assert_eq!(json_of(&sent), json!({"model_id": "new"}));
    let model = settled(&r, "new");
    assert_eq!(model["state"], "created", "{model}");
    assert_eq!(model["error"], "");
    assert_eq!(model["dimension"], 3);
    assert_eq!(model["model_definition"]["name"], "ivf");
    assert!(model["model_blob"].as_str().is_some_and(|b| b.len() > 100));
    // A trained model is deleted like any other.
    let gone = call(&r, "DELETE", "/_plugins/_knn/models/new", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_model_with_sixty_four_centroids_trains_to_created() {
    let r = rig_trained_by(Rows(2600), 64 << 20);
    let body = json!({"training_index": "train", "training_field": "v", "dimension": 3,
        "method": {"name": "ivf", "engine": "faiss", "space_type": "l2",
                   "parameters": {"nlist": 64, "nprobes": 2}}})
    .to_string();
    let sent = call(&r, "POST", "/_plugins/_knn/models/many/_train", Some(&body));
    assert_eq!(sent.status, 200, "{}", sent.text());
    let model = settled(&r, "many");
    assert_eq!(model["state"], "created", "{model}");
    let blob = loaded_blob(&r, "many");
    let parsed = oss_format::parse_model(&blob).expect("a checksummed trained model");
    assert_eq!(parsed.header().dimension, 3);
    assert_eq!(parsed.header().nlist, 64);
}

// docs/specs/knn-plugin-api AC-28: a blob over 1 MiB is its own object.
#[test]
fn a_blob_over_a_mebibyte_is_its_own_object_and_a_delete_removes_it() {
    // One MiB of centroid floats; the header and checksum put it 28 bytes over.
    let dim = 8192;
    let nlist = 32;
    let r = rig_of_dimension(Wide { rows: 1300, dim }, 256 << 20, dim as u32);
    let body = json!({"training_index": "train", "training_field": "v", "dimension": dim,
        "method": {"name": "ivf", "engine": "faiss", "space_type": "l2",
                   "parameters": {"nlist": nlist, "nprobes": 2}}})
    .to_string();
    let sent = call(&r, "POST", "/_plugins/_knn/models/big/_train", Some(&body));
    assert_eq!(sent.status, 200, "{}", sent.text());
    let model = settled_within(&r, "big", 12_000);
    assert_eq!(model["state"], "created", "{model}");
    assert_eq!(model["model_blob"], "");
    let bytes = model["blob_bytes"].as_u64().expect("blob_bytes");
    assert!(bytes > 1 << 20, "{bytes}");
    assert_eq!(bytes, (1 << 20) + 28, "centroids plus header and checksum");
    assert!(model["blob_crc"].is_u64(), "{model}");
    let run = model["run"].as_str().expect("run").to_owned();
    let key = format!("knn/models/blobs/big/{run}");
    let head = r.store.head(&key).expect("head").expect("object");
    assert_eq!(head.len, bytes);
    let reads = r.store.meter().count(S3Op::Get);
    let blob = loaded_blob(&r, "big");
    let parsed = oss_format::parse_model(&blob).expect("a checksummed trained model");
    assert_eq!(blob.len() as u64, bytes);
    assert_eq!(parsed.header().dimension, dim as u32);
    assert_eq!(parsed.header().nlist, nlist);
    assert_eq!(model["blob_crc"].as_u64(), Some(u64::from(parsed.crc())));
    assert_eq!(r.store.meter().count(S3Op::Get).checked_sub(reads), Some(3));
    let reads = r.store.meter().count(S3Op::Get);
    let gone = call(&r, "DELETE", "/_plugins/_knn/models/big", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    assert!(r.store.head(&key).expect("head").is_none(), "object stays");
    assert_eq!(r.store.meter().count(S3Op::Get).checked_sub(reads), Some(3));
    assert_eq!(r.store.meter().count(S3Op::Put), 7);
    assert_eq!(r.store.meter().count(S3Op::Delete), 3);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn an_id_is_generated_when_the_request_names_none() {
    let r = rig_with_index();
    let sent = call(
        &r,
        "POST",
        "/_plugins/_knn/models/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(sent.status, 200, "{}", sent.text());
    let id = json_of(&sent)["model_id"].as_str().unwrap().to_owned();
    assert!(!id.is_empty());
    assert_eq!(settled(&r, &id)["state"], "created");
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn too_few_vectors_leave_a_failed_model_with_the_reason() {
    let r = rig_trained_by(Rows(2), 64 << 20);
    let sent = call(
        &r,
        "POST",
        "/_plugins/_knn/models/few/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(sent.status, 200, "{}", sent.text());
    let model = settled(&r, "few");
    assert_eq!(model["state"], "failed", "{model}");
    let error = model["error"].as_str().unwrap();
    assert!(error.starts_with("Failed to execute training. "), "{error}");
    assert!(error.contains("Number of training points (2)"), "{error}");
    assert_eq!(model["model_blob"], "");
}

// docs/specs/knn-plugin-api AC-23
#[test]
fn a_training_pool_that_cannot_hold_the_run_is_429_and_stores_nothing() {
    let r = rig_trained_by(Rows(400), 1 << 20);
    let sent = call(
        &r,
        "POST",
        "/_plugins/_knn/models/big/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(sent.status, 429, "{}", sent.text());
    assert!(
        reason(&sent).contains("serverless.knn.training_mb"),
        "{}",
        sent.text()
    );
    let got = call(&r, "GET", "/_plugins/_knn/models/big", None);
    assert_eq!(got.status, 404);
}

struct PublicationFault {
    store: Arc<Emulator>,
    failures: u32,
}

impl VectorSampler for PublicationFault {
    fn sample(
        &self,
        index: &str,
        shard: u32,
        field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), String> {
        Rows(400).sample(index, shard, field, reservoir)?;
        self.store.fail_next(S3Op::Put, self.failures);
        Ok(())
    }
}

#[test]
fn a_training_job_recovers_from_a_transient_write_or_records_a_terminal_failure() {
    for (failures, state) in [(1, "created"), (3, "failed")] {
        let store = Arc::new(Emulator::new(1 << 28, 5));
        let sampler = PublicationFault {
            store: Arc::clone(&store),
            failures,
        };
        let r = rig_with_store(sampler, 64 << 20, 3, store);
        let reply = call(
            &r,
            "POST",
            "/_plugins/_knn/models/model/_train",
            Some(&ivf("train", "v", 3)),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        let model = settled(&r, "model");
        assert_eq!(model["state"], state, "{model}");
        if state == "failed" {
            assert_eq!(
                model["error"],
                "Failed to execute training. the model could not be stored"
            );
        }
    }
}

struct PanickingSampler;

impl VectorSampler for PanickingSampler {
    fn sample(&self, _: &str, _: u32, _: &str, _: &mut Reservoir) -> Result<(), String> {
        panic!("test sampler panic");
    }
}

#[test]
fn a_panicking_sampler_leaves_a_deletable_failed_model() {
    let r = rig_trained_by(PanickingSampler, 64 << 20);
    let reply = call(
        &r,
        "POST",
        "/_plugins/_knn/models/model/_train",
        Some(&ivf("train", "v", 3)),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let model = settled(&r, "model");
    assert_eq!(model["state"], "failed", "{model}");
    assert_eq!(
        model["error"],
        "Failed to execute training. training stopped unexpectedly"
    );
    assert_eq!(
        call(&r, "DELETE", "/_plugins/_knn/models/model", None).status,
        200
    );
}
