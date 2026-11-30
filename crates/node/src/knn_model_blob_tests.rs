//! `load_blob`'s tests; compiled only under `#[cfg(test)]`.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_format::ModelSpace;
use oss_mem::{BudgetConfig, Pool};

use super::*;
use crate::knn_model_doc::{Object, State, document, document_with_object};
use crate::knn_train_request::TrainRequest;
use crate::knn_trainer::{TrainSpec, train};

const BUF: usize = 1 << 16;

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

fn rig(pool: usize) -> (KnnModelService, MemoryBudget) {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 26, 3));
    let config = BudgetConfig::new(1 << 30)
        .with_pool(Pool::RequestBodies, pool)
        .unwrap();
    (
        KnnModelService::new(&store, "", BUF),
        MemoryBudget::new(&config),
    )
}

// docs/specs/knn-plugin-api AC-30
#[test]
fn an_inline_blob_and_an_object_blob_read_back_as_written() {
    let (service, budget) = rig(64 << 20);
    let blob = blob();
    let inline = document("a", &request(), "n", State::Created, &blob, "", 1);
    service.put("a", &inline, true).unwrap();
    assert_eq!(
        load_blob(&service, &budget, "a").unwrap(),
        Some(blob.clone())
    );

    let crc = oss_format::parse_model(&blob).unwrap().crc();
    service.put_blob("b", "r1", &blob).unwrap();
    let object = Object {
        run: "r1",
        bytes: blob.len(),
        crc,
    };
    let doc = document_with_object("b", &request(), "n", object, 1);
    service.put("b", &doc, true).unwrap();
    assert_eq!(load_blob(&service, &budget, "b").unwrap(), Some(blob));
    assert_eq!(budget.in_use(Pool::RequestBodies), 0, "released");
}

// docs/specs/knn-plugin-api AC-30
#[test]
fn a_missing_model_is_none_a_training_one_is_refused_and_a_wrong_object_fails() {
    let (service, budget) = rig(64 << 20);
    assert_eq!(load_blob(&service, &budget, "nope").unwrap(), None);
    let training = document("t", &request(), "n", State::Training, &[], "", 1);
    service.put("t", &training, true).unwrap();
    assert_eq!(load_blob(&service, &budget, "t").unwrap_err().status(), 400);

    let blob = blob();
    service.put_blob("w", "r1", &blob).unwrap();
    let object = Object {
        run: "r1",
        bytes: blob.len(),
        crc: 1,
    };
    let doc = document_with_object("w", &request(), "n", object, 1);
    service.put("w", &doc, true).unwrap();
    assert_eq!(load_blob(&service, &budget, "w").unwrap_err().status(), 500);
}

// docs/specs/knn-plugin-api AC-30
#[test]
fn a_pool_too_small_for_the_buffers_is_429() {
    let (service, budget) = rig(1 << 20);
    assert_eq!(load_blob(&service, &budget, "a").unwrap_err().status(), 429);
}
