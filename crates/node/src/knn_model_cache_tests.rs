//! `ModelCache`'s tests; compiled only under `#[cfg(test)]`.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_format::ModelSpace;
use oss_mem::{BudgetConfig, Pool};

use super::*;
use crate::knn_model_doc::{State as DocState, document};
use crate::knn_train_request::TrainRequest;
use crate::knn_trainer::{TrainSpec, train};

fn request() -> TrainRequest {
    TrainRequest {
        training_index: "t".into(),
        training_field: "v".into(),
        dimension: 4,
        space: "l2".into(),
        nlist: 3,
        nprobes: 2,
        pq: None,
        description: String::new(),
        max_training_vectors: 10,
        search_size: 10,
    }
}

fn blob() -> Vec<u8> {
    let mut sample = Vec::new();
    for c in [0.0f32, 10.0, -10.0] {
        for i in 0..30 {
            sample.extend((0..4).map(|j| c + (i % 5) as f32 * 0.01 + j as f32));
        }
    }
    train(
        &sample,
        &TrainSpec {
            dimension: 4,
            nlist: 3,
            space: ModelSpace::L2,
            pq_m: None,
            points_per_centroid: 256,
        },
    )
    .unwrap()
}

fn rig(pool: usize) -> (ModelCache, KnnModelService, Arc<MemoryBudget>) {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 26, 3));
    let config = BudgetConfig::new(1 << 30)
        .with_pool(Pool::RequestBodies, 64 << 20)
        .unwrap()
        .with_pool(Pool::KnnModels, pool)
        .unwrap();
    let budget = Arc::new(MemoryBudget::new(&config));
    let writer = KnnModelService::new(&store, "", 1 << 16);
    let cache = ModelCache::new(
        KnnModelService::new(&store, "", 1 << 16),
        Arc::clone(&budget),
    );
    (cache, writer, budget)
}

fn store(service: &KnnModelService, id: &str) {
    let doc = document(id, &request(), "n", DocState::Created, &blob(), "", 1);
    service.put(id, &doc, true).unwrap();
}

/// Replaces the stored model with one that is still training, which a read refuses.
fn unstore(service: &KnnModelService, id: &str) {
    let doc = document(id, &request(), "n", DocState::Training, &[], "", 2);
    service.put(id, &doc, false).unwrap();
}

fn one_model_bytes() -> usize {
    resident("m", &blob()).unwrap().resident_bytes()
}

// docs/specs/knn-plugin-api AC-34
#[test]
fn a_model_is_read_once_charged_to_the_pool_and_registered_with_the_engine() {
    let (cache, service, budget) = rig(1 << 20);
    store(&service, "t1a");
    let first = cache.get("t1a").unwrap().unwrap();
    assert_eq!(budget.in_use(Pool::KnnModels), first.resident_bytes());
    assert_eq!(
        budget.in_use(Pool::RequestBodies),
        0,
        "the read's buffers are released"
    );
    assert!(lucene_index::ivf_vectors::model("t1a").is_some());
    // A second use reads nothing: the model is shared, though the stored one is now unreadable.
    unstore(&service, "t1a");
    let second = cache.get("t1a").unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(budget.in_use(Pool::KnnModels), first.resident_bytes());
    assert_eq!(cache.len(), 1);
}

// docs/specs/knn-plugin-api AC-34
#[test]
fn a_model_that_is_not_stored_is_none_and_the_lookup_names_it() {
    let (cache, _service, _budget) = rig(1 << 20);
    assert!(cache.get("nope").unwrap().is_none());
    let e = cache.model("nope").unwrap_err();
    assert!(e.reason.contains(r#"Model "nope" does not exist"#), "{e:?}");
}

// docs/specs/knn-plugin-api AC-34
#[test]
fn the_least_recently_used_idle_model_is_closed_to_make_room() {
    let one = one_model_bytes();
    let (cache, service, budget) = rig(one * 2);
    for id in ["t3a", "t3b", "t3c"] {
        store(&service, id);
    }
    drop(cache.get("t3a").unwrap());
    drop(cache.get("t3b").unwrap());
    // `a` is the older: `c` closes it.
    drop(cache.get("t3c").unwrap());
    assert_eq!(cache.len(), 2);
    assert!(lucene_index::ivf_vectors::model("t3a").is_none());
    assert!(lucene_index::ivf_vectors::model("t3b").is_some());
    assert_eq!(budget.in_use(Pool::KnnModels), one * 2);
    // A touch makes `b` the newer: `a` read again closes `c`.
    drop(cache.get("t3b").unwrap());
    drop(cache.get("t3a").unwrap());
    assert!(lucene_index::ivf_vectors::model("t3c").is_none());
}

// docs/specs/knn-plugin-api AC-34
#[test]
fn a_model_in_use_is_not_closed_and_one_that_cannot_fit_is_429() {
    let one = one_model_bytes();
    let (cache, service, _budget) = rig(one);
    store(&service, "t4a");
    store(&service, "t4b");
    let held = cache.get("t4a").unwrap().unwrap();
    let e = cache.get("t4b").unwrap_err();
    assert_eq!(e.status(), 429);
    assert!(
        e.as_exception()
            .unwrap()
            .reason()
            .contains("serverless.knn.models_mb"),
        "{e:?}"
    );
    assert_eq!(cache.len(), 1, "the model in use stays");
    drop(held);
    assert!(
        cache.get("t4b").unwrap().is_some(),
        "idle again, it makes room"
    );
    // A pool smaller than any model refuses every one.
    let (none, service, _) = rig(0);
    store(&service, "t4a");
    assert_eq!(none.get("t4a").unwrap_err().status(), 429);
}

// docs/specs/knn-plugin-api AC-34
#[test]
fn a_forgotten_model_is_read_again() {
    let (cache, service, budget) = rig(1 << 20);
    store(&service, "t5a");
    drop(cache.get("t5a").unwrap());
    cache.forget("t5a");
    assert!(cache.is_empty());
    assert_eq!(budget.in_use(Pool::KnnModels), 0);
    assert!(lucene_index::ivf_vectors::model("t5a").is_none());
    unstore(&service, "t5a");
    assert_eq!(cache.get("t5a").unwrap_err().status(), 400, "read again");
}

// docs/specs/knn-plugin-api AC-36
#[test]
fn the_search_loader_makes_a_stored_model_resident_and_refuses_the_rest() {
    use oss_reader::knn::models::ModelLoader;
    let (cache, service, _budget) = rig(1 << 20);
    store(&service, "t6a");
    cache.load("t6a").unwrap();
    assert_eq!(cache.len(), 1);
    assert!(
        cache
            .load("t6missing")
            .unwrap_err()
            .contains("model [t6missing] does not exist")
    );
    unstore(&service, "t6b");
    let e = cache.load("t6b").unwrap_err();
    assert!(e.contains("model [t6b] could not be loaded"), "{e}");
}
