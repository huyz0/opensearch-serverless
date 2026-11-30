//! docs/specs/knn-plugin-api slice 3: the model store's routes.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::DocKind;
use oss_mem::MemoryBudget;
use oss_meta::DocSet;
use oss_node::knn_model_route::{KnnModelService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

const BUF: usize = 1 << 16;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(KnnModelService::new(&blobs, "", BUF));
    let router = routes(Router::new(), &service).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn model(id: &str, state: &str) -> Value {
    json!({"model_id": id, "model_blob": "AAEC", "state": state,
           "timestamp": "2026-11-28T00:00:00Z", "description": "d", "error": "",
           "space_type": "l2", "dimension": 4, "engine": "faiss"})
}

fn put(r: &Rig, id: &str, state: &str) {
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let set = DocSet::new(blobs, "", DocKind::KnnModels).expect("set");
    let mut marker = vec![0u8; BUF];
    set.put_counted(
        id,
        model(id, state).to_string().as_bytes(),
        false,
        &mut marker,
    )
    .expect("put");
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

fn json_of(reply: &support::Reply) -> Value {
    serde_json::from_str(&reply.text()).expect("json")
}

// AC-10
#[test]
fn a_stored_model_is_read_as_its_source_and_a_missing_one_is_404() {
    let r = rig();
    put(&r, "m1", "created");
    let got = call(&r, "GET", "/_plugins/_knn/models/m1", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert_eq!(json_of(&got), model("m1", "created"));
    let none = call(&r, "GET", "/_plugins/_knn/models/nope", None);
    assert_eq!(none.status, 404, "{}", none.text());
    assert!(none.text().contains("resource_not_found_exception"));
    assert!(
        none.text().contains(r#"Model \"nope\" does not exist"#),
        "{}",
        none.text()
    );
}

// AC-11
#[test]
fn a_delete_removes_a_model_and_refuses_one_that_is_training() {
    let r = rig();
    put(&r, "done", "created");
    put(&r, "busy", "training");
    let gone = call(&r, "DELETE", "/_plugins/_knn/models/done", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    assert_eq!(
        call(&r, "GET", "/_plugins/_knn/models/done", None).status,
        404
    );
    assert_eq!(
        call(&r, "DELETE", "/_plugins/_knn/models/done", None).status,
        404
    );
    let busy = call(&r, "DELETE", "/_plugins/_knn/models/busy", None);
    assert_eq!(busy.status, 400, "{}", busy.text());
    assert_eq!(
        call(&r, "GET", "/_plugins/_knn/models/busy", None).status,
        200
    );
}

// AC-12
#[test]
fn a_search_pages_models_in_id_order_and_serves_match_all_and_ids_only() {
    let r = rig();
    for id in ["c", "a", "b"] {
        put(&r, id, "created");
    }
    let all = json_of(&call(
        &r,
        "POST",
        "/_plugins/_knn/models/_search",
        Some("{}"),
    ));
    assert_eq!(all["hits"]["total"]["value"], 3);
    let ids: Vec<&str> = all["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(all["hits"]["hits"][0]["_index"], ".opensearch-knn-models");
    assert_eq!(all["hits"]["hits"][0]["_source"], model("a", "created"));
    let page = json_of(&call(
        &r,
        "GET",
        "/_plugins/_knn/models/_search?from=1&size=1",
        None,
    ));
    assert_eq!(page["hits"]["hits"].as_array().expect("hits").len(), 1);
    assert_eq!(page["hits"]["hits"][0]["_id"], "b");
    let by_ids = json_of(&call(
        &r,
        "POST",
        "/_plugins/_knn/models/_search",
        Some(r#"{"query":{"ids":{"values":["c","zz"]}}}"#),
    ));
    assert_eq!(by_ids["hits"]["total"]["value"], 1);
    let refused = call(
        &r,
        "POST",
        "/_plugins/_knn/models/_search",
        Some(r#"{"query":{"match":{"state":"created"}}}"#),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
}

// AC-13
#[test]
fn a_read_costs_the_marker_and_the_content_and_nothing_lists() {
    let r = rig();
    put(&r, "m1", "created");
    let before = (
        r.store.meter().count(S3Op::Get),
        r.store.meter().count(S3Op::List),
    );
    assert_eq!(
        call(&r, "GET", "/_plugins/_knn/models/m1", None).status,
        200
    );
    let after = (
        r.store.meter().count(S3Op::Get),
        r.store.meter().count(S3Op::List),
    );
    assert_eq!(after.0 - before.0, 2, "marker GET and content GET");
    assert_eq!(after.1, before.1, "no LIST");
}

// AC-16: the training request's checks against the recording.
mod train {
    use super::*;
    use oss_format::IndexRecord;
    use oss_mem::{BudgetConfig, Pool};
    use oss_meta::{DeleteMode, DescriptorStore};
    use oss_node::knn_train_route::{KnnTrainService, VectorSampler, routes as train_routes};
    use oss_reader::knn::sample::Reservoir;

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

    fn rig_with_index() -> Rig {
        rig_trained_by(Rows(400), 64 << 20)
    }

    fn rig_trained_by(sampler: impl VectorSampler + 'static, training: usize) -> Rig {
        let store = Arc::new(Emulator::new(1 << 28, 5));
        let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
        let descriptors =
            DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).expect("ds");
        let mut record = IndexRecord::new("train", "u1", 1);
        record.mapping = Some(
            r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}"#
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
        for _ in 0..500 {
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
            reason(&sent).contains("OSS_KNN_TRAINING_MB"),
            "{}",
            sent.text()
        );
        let got = call(&r, "GET", "/_plugins/_knn/models/big", None);
        assert_eq!(got.status, 404);
    }
}

// AC-24: a model an index names is not deleted.
mod in_use {
    use super::*;
    use oss_format::IndexRecord;
    use oss_meta::{DeleteMode, DescriptorStore};
    use oss_node::knn_model_refs::ModelRefs;

    struct Refs {
        rig: Rig,
        refs: Arc<ModelRefs>,
        descriptors: DescriptorStore,
    }

    fn rig_with_refs() -> Refs {
        let store = Arc::new(Emulator::new(1 << 28, 5));
        let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
        let descriptors =
            || DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).expect("ds");
        let refs = Arc::new(ModelRefs::new(&blobs, "", BUF));
        let models = Arc::new(
            KnnModelService::new(&blobs, "", BUF).with_refs(Arc::clone(&refs), descriptors()),
        );
        let router = routes(Router::new(), &models).expect("routes");
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let budget = MemoryBudget::new(&support::budget_config());
        let server =
            Server::start(listener, support::server_config(), router, &budget).expect("starts");
        Refs {
            rig: Rig { server, store },
            refs,
            descriptors: descriptors(),
        }
    }

    /// An index `name` whose mapping names `model`, and the reference to it.
    fn name(r: &Refs, name: &str, model: &str) {
        let mut record = IndexRecord::new(name, "u", 1);
        record.mapping = Some(
            json!({"properties": {"v": {"type": "knn_vector", "model_id": model}}})
                .to_string()
                .into(),
        );
        r.descriptors
            .create(&record, 1, &mut vec![0u8; BUF])
            .expect("create");
        r.refs.add(model, name).expect("ref");
    }

    // docs/specs/knn-plugin-api AC-24
    #[test]
    fn a_model_named_by_an_index_is_409_and_an_unnamed_one_deletes() {
        let r = rig_with_refs();
        put(&r.rig, "m1", "created");
        put(&r.rig, "free", "created");
        name(&r, "ix", "m1");
        name(&r, "iy", "m1");
        let refused = call(&r.rig, "DELETE", "/_plugins/_knn/models/m1", None);
        assert_eq!(refused.status, 409, "{}", refused.text());
        assert_eq!(
            json_of(&refused)["error"]["reason"],
            "Cannot delete model [m1].  Model is in use by the following indices [ix, iy], which must be deleted first."
        );
        assert_eq!(json_of(&refused)["error"]["type"], "delete_model_exception");
        // The refused delete left the model, and a free one goes.
        assert_eq!(
            call(&r.rig, "GET", "/_plugins/_knn/models/m1", None).status,
            200
        );
        let gone = call(&r.rig, "DELETE", "/_plugins/_knn/models/free", None);
        assert_eq!(gone.status, 200, "{}", gone.text());
    }

    // docs/specs/knn-plugin-api AC-24
    #[test]
    fn a_reference_to_an_index_that_is_gone_or_no_longer_maps_the_model_is_pruned() {
        let r = rig_with_refs();
        put(&r.rig, "m2", "created");
        // Named, but no such index.
        r.refs.add("m2", "gone").expect("ref");
        // Named, and the index exists without the model.
        let record = IndexRecord::new("plain", "u2", 1);
        r.descriptors
            .create(&record, 1, &mut vec![0u8; BUF])
            .expect("create");
        r.refs.add("m2", "plain").expect("ref");
        let deleted = call(&r.rig, "DELETE", "/_plugins/_knn/models/m2", None);
        assert_eq!(deleted.status, 200, "{}", deleted.text());
        // The delete ended, so an index may name a model of that id again.
        r.refs.add("m2", "later").expect("a new reference");
    }
}
