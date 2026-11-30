//! docs/specs/knn-plugin-api AC-24: a model an index names is not deleted.

use crate::knn_models::{BUF, Rig, call, json_of, put};
use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_mem::MemoryBudget;
use oss_node::knn_model_route::{KnnModelService, routes};
use oss_rest::{Router, Server};
use serde_json::json;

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
    let models =
        Arc::new(KnnModelService::new(&blobs, "", BUF).with_refs(Arc::clone(&refs), descriptors()));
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
