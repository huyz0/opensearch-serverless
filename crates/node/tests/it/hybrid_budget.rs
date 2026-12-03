//! docs/specs/hybrid-query AC-9: a `hybrid` search costs what the same search
//! costs: the sub-queries share one open, so they add no object-store request
//! and no round trip (docs/request-budgets.md).

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, Rounds};
use oss_mem::MemoryBudget;
use oss_node::search::start_reader;
use oss_testkit::budget;

use crate::search_pipeline::Held;
use crate::support::{budget_config, loaded, request, server_config};

/// Each call is held this long, so calls sent together overlap.
const DELAY: Duration = Duration::from_millis(20);

const FUSE: &str = r#"{"phase_results_processors":[{"normalization-processor":{"normalization":{"technique":"min_max"},"combination":{"technique":"arithmetic_mean","parameters":{"weights":[0.4,0.6]}}}}]}"#;

#[test]
fn a_cold_hybrid_search_then_a_warm_one() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    assert!(service.set_search_pipelines(
        Arc::new(Held(HashMap::from([("fuse", FUSE)]))),
        Arc::new(std::sync::atomic::AtomicBool::new(true))
    ));
    let rounds = store.store();
    let search = || {
        let r = request(
            server.local_addr(),
            "POST",
            "/compat-term/_search?search_pipeline=fuse",
            Some(
                br#"{"query":{"hybrid":{"queries":[{"term":{"title":"brown"}},{"match":{"title":"fox"}}]}}}"#,
            ),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.text().contains(r#""_score":"#), "{}", r.text());
    };

    rounds.reset(DELAY);
    let before = rounds.meter().total();
    search();
    let detail = rounds.detail();
    budget::check(
        "search.hybrid.cold.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check(
        "search.hybrid.cold.round_trips",
        rounds.depth() as u64,
        &detail,
    );

    rounds.reset(DELAY);
    let before = rounds.meter().total();
    search();
    budget::check(
        "search.hybrid.warm.requests",
        rounds.meter().total() - before,
        &rounds.detail(),
    );
}

/// The object-store requests a cold hybrid search of `body` costs, on a store
/// of its own.
fn cold_requests(body: &'static [u8]) -> u64 {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    assert!(service.set_search_pipelines(
        Arc::new(Held(HashMap::from([("fuse", FUSE)]))),
        Arc::new(std::sync::atomic::AtomicBool::new(true))
    ));
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/compat-term/_search?search_pipeline=fuse",
        Some(body),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    rounds.meter().total() - before
}

#[test]
fn an_explain_adds_no_object_store_request_to_a_cold_hybrid_search() {
    let plain = br#"{"query":{"hybrid":{"queries":[{"term":{"title":"brown"}},{"match":{"title":"fox"}}]}}}"#;
    let explained = br#"{"query":{"hybrid":{"queries":[{"term":{"title":"brown"}},{"match":{"title":"fox"}}]}},"explain":true}"#;
    assert_eq!(cold_requests(explained), cold_requests(plain));
}
