//! docs/specs/request-budgets/SPEC.md AC-5: the reader's search, held to
//! docs/request-budgets.md.

use std::net::TcpListener;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, Rounds};
use oss_mem::MemoryBudget;
use oss_node::search::start_reader;
use oss_testkit::budget;

use crate::support::{budget_config, loaded, request, server_config};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

/// Each call is held this long, so calls sent together overlap.
const DELAY: Duration = Duration::from_millis(20);

#[test]
fn a_cold_search_then_a_warm_one() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, _service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    let rounds = store.store();
    let search = || {
        let r = request(
            server.local_addr(),
            "POST",
            "/compat-term/_search",
            Some(br#"{"query":{"term":{"title":"brown"}}}"#),
        );
        assert_eq!(r.status, 200, "{}", r.text());
    };

    rounds.reset(DELAY);
    let before = rounds.meter().total();
    search();
    let detail = rounds.detail();
    budget::check(
        "search.cold.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check("search.cold.round_trips", rounds.depth() as u64, &detail);

    rounds.reset(DELAY);
    let before = rounds.meter().total();
    search();
    budget::check(
        "search.warm.requests",
        rounds.meter().total() - before,
        &rounds.detail(),
    );
}

/// A cold search over an index of three shards reads its descriptor once,
/// for the plan, and each shard's commit and opening files.
#[cfg(feature = "coordinator")]
#[test]
fn a_cold_search_over_three_shards_reads_one_descriptor() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    put_variant(&store, "compat-term", "three", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
    });
    for shard in 1..3 {
        put_shard_copy(&store, "compat-term", "compat-term-uuid", shard);
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, _service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    let rounds = store.store();
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/three/_search",
        Some(br#"{"query":{"term":{"title":"brown"}}}"#),
    );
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

/// A routed search whose shard 0 stays closed plans from the shape kept
/// from its first descriptor read: the second costs nothing.
#[cfg(feature = "coordinator")]
#[test]
fn a_routed_search_away_from_shard_0_plans_again_without_a_request() {
    let store = loaded(Rounds::new(Emulator::new(64 << 20, 1)));
    put_variant(&store, "compat-term", "three", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
    });
    for shard in 1..3 {
        put_shard_copy(&store, "compat-term", "compat-term-uuid", shard);
    }
    let routing = oss_cluster::routing::DocumentRouting::legacy_scaled(3, 1, 3).expect("layout");
    let value = (0..64)
        .map(|n| format!("r{n}"))
        .find(|r| routing.shard_for(r, Some(r)) == Ok(2))
        .expect("a value");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, _service) = start_reader(
        listener,
        server_config(),
        store.clone(),
        "",
        "node-1",
        &memory,
    )
    .expect("starts");
    let rounds = store.store();
    let path = format!("/three/_search?routing={value}");
    let search = || {
        let before = rounds.meter().total();
        let r = request(
            server.local_addr(),
            "POST",
            &path,
            Some(br#"{"query":{"term":{"title":"brown"}}}"#),
        );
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
