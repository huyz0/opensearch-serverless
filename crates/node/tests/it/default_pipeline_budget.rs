//! docs/specs/search-pipelines: with search pipelines installed, a search
//! that names none costs what it costs without them, because the index's
//! default pipeline is read from a shard the search visits.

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
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

/// Each call is held this long, so calls sent together overlap.
const DELAY: Duration = Duration::from_millis(20);

const TERM: &[u8] = br#"{"query":{"term":{"title":"brown"}}}"#;

type Store = Arc<oss_blob::PooledStore<Rounds<Emulator>>>;

fn start(store: &Store) -> (oss_rest::Server, Box<dyn std::any::Any>) {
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
        Arc::new(Held(HashMap::from([("cut", crate::search_pipeline::CUT)]))),
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    ));
    (server, Box::new(service))
}

#[test]
fn a_cold_search_then_a_warm_one_cost_the_same_with_pipelines_on() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    let (server, _service) = start(&store);
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/compat-term/_search",
        Some(TERM),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let detail = rounds.detail();
    budget::check(
        "search.cold.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check("search.cold.round_trips", rounds.depth() as u64, &detail);
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/compat-term/_search",
        Some(TERM),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    budget::check(
        "search.warm.requests",
        rounds.meter().total() - before,
        &rounds.detail(),
    );
}

#[cfg(feature = "coordinator")]
fn three_shards() -> Store {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    put_variant(&store, "compat-term", "three", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
    });
    for shard in 1..3 {
        put_shard_copy(&store, "compat-term", "compat-term-uuid", shard);
    }
    store
}

#[cfg(feature = "coordinator")]
#[test]
fn a_cold_search_over_three_shards_costs_the_same_with_pipelines_on() {
    let store = three_shards();
    let (server, _service) = start(&store);
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(server.local_addr(), "POST", "/three/_search", Some(TERM));
    assert_eq!(r.status, 200, "{}", r.text());
    let detail = rounds.detail();
    budget::check(
        "search.cold.shards3.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check(
        "search.cold.shards3.round_trips",
        rounds.depth() as u64,
        &detail,
    );
}

#[cfg(feature = "coordinator")]
#[test]
fn a_routed_search_away_from_shard_0_opens_no_shard_it_does_not_search_with_pipelines_on() {
    let store = three_shards();
    let routing = oss_cluster::routing::DocumentRouting::legacy_scaled(3, 1, 3).expect("layout");
    let value = (0..64)
        .map(|n| format!("r{n}"))
        .find(|r| routing.shard_for(r, Some(r)) == Ok(2))
        .expect("a value");
    let (server, _service) = start(&store);
    let rounds = store.store();
    let path = format!("/three/_search?routing={value}");
    let search = || {
        let before = rounds.meter().total();
        let r = request(server.local_addr(), "POST", &path, Some(TERM));
        assert_eq!(r.status, 200, "{}", r.text());
        rounds.meter().total() - before
    };
    assert_eq!(
        search(),
        3,
        "the descriptor, then shard 2's commit and opening files"
    );
    assert_eq!(search(), 0, "{}", rounds.detail());
}

const ALL: &[u8] = br#"{"query":{"match_all":{}},"size":10}"#;

/// Names `cut` as the index's search pipeline, in the settings of a variant of `compat-term`.
fn with_cut(store: &Store, name: &str, edit: impl Fn(&str) -> String) {
    crate::support::put_variant(store, "compat-term", name, |j| {
        edit(&j.replace(
            r#""settings":{}"#,
            r#""settings":{"index.search.default_pipeline":"cut"}"#,
        ))
    });
}

fn hits(body: &str) -> usize {
    body.matches(r#""_index":"#).count()
}

#[test]
fn an_index_default_runs_on_the_first_search_at_the_cost_of_a_search_without_one() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    with_cut(&store, "cutting", str::to_owned);
    let (server, _service) = start(&store);
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(server.local_addr(), "POST", "/cutting/_search", Some(ALL));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(hits(&r.text()), 1, "the default truncates: {}", r.text());
    let detail = rounds.detail();
    budget::check(
        "search.cold.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check("search.cold.round_trips", rounds.depth() as u64, &detail);
}

#[cfg(feature = "coordinator")]
#[test]
fn an_index_default_over_three_shards_runs_at_the_cost_of_a_search_without_one() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    with_cut(&store, "three", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
    });
    for shard in 1..3 {
        put_shard_copy(&store, "compat-term", "compat-term-uuid", shard);
    }
    let (server, _service) = start(&store);
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(server.local_addr(), "POST", "/three/_search", Some(ALL));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(hits(&r.text()), 1, "the default truncates: {}", r.text());
    let detail = rounds.detail();
    budget::check(
        "search.cold.shards3.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check(
        "search.cold.shards3.round_trips",
        rounds.depth() as u64,
        &detail,
    );
}

#[test]
fn a_search_that_names_a_missing_pipeline_reads_nothing() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    let (server, _service) = start(&store);
    let rounds = store.store();
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/compat-term/_search?search_pipeline=nope",
        Some(TERM),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(rounds.meter().total() - before, 0, "{}", rounds.detail());
}
