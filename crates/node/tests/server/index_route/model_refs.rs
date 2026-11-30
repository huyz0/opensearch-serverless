//! docs/specs/knn-plugin-api AC-36: a create records the models its mapping names.

use super::{BUF, NOW, Rig, call, record, rig_knn};
use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_mem::MemoryBudget;
use oss_meta::{DeleteMode, DescriptorStore, PitClock};
use oss_node::index_route::{IndexService, ModelRefHooks, routes};
use oss_rest::{Router, Server};

fn rig_models(hooks: ModelRefHooks) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let clock: PitClock = Arc::new(|| NOW);
    let descriptors = || {
        DescriptorStore::new(
            Arc::clone(&store) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("names")
    };
    let service = IndexService::new(descriptors(), clock, BUF)
        .with_knn(true)
        .with_model_refs(hooks);
    let router = routes(Router::new(), Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        descriptors: descriptors(),
        store,
    }
}

const MODEL_MAPPING: &str = r#"{"mappings":{"properties":{"a":{"type":"knn_vector","model_id":"m1"},"b":{"type":"knn_vector","model_id":"m2"}}}}"#;

/// Hooks that record each reference, refusing the model `refuse`.
fn recording(refuse: &'static str) -> (ModelRefHooks, Arc<std::sync::Mutex<Vec<String>>>) {
    let held = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let add = Arc::clone(&held);
    let hooks = ModelRefHooks {
        add: Arc::new(move |model, index| {
            if model == refuse {
                return Err(oss_rest::RestError::illegal_argument("being deleted"));
            }
            add.lock().unwrap().push(format!("{model}:{index}"));
            Ok(())
        }),
    };
    (hooks, held)
}

// docs/specs/knn-plugin-api AC-36
#[test]
fn a_create_records_each_model_it_names_and_a_refused_one_creates_nothing() {
    let (hooks, held) = recording("none");
    let r = rig_models(hooks);
    let made = call(&r, "PUT", "/mi", Some(MODEL_MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(*held.lock().unwrap(), ["m1:mi", "m2:mi"]);

    let (hooks, _held) = recording("m2");
    let r = rig_models(hooks);
    let refused = call(&r, "PUT", "/mi", Some(MODEL_MAPPING));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(record(&r, "mi").is_none());
}

// docs/specs/knn-plugin-api AC-36
#[test]
fn a_second_create_of_the_name_fails_and_without_hooks_a_model_field_is_unsupported() {
    let (hooks, _held) = recording("none");
    let r = rig_models(hooks);
    assert_eq!(call(&r, "PUT", "/mi", Some(MODEL_MAPPING)).status, 200);
    let again = call(&r, "PUT", "/mi", Some(MODEL_MAPPING));
    assert_eq!(again.status, 400, "{}", again.text());
    let plain = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    assert_ne!(call(&plain, "PUT", "/mi", Some(MODEL_MAPPING)).status, 200);
}
