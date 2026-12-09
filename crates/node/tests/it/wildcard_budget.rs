//! docs/specs/wildcard-field AC-6, AC-8: a cold pattern search over a published
//! `wildcard` shard, held to docs/request-budgets.md, and the field's size
//! against the same lines as a `keyword`.

#![cfg(feature = "writer")]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, Rounds};
use oss_mem::MemoryBudget;
use oss_node::search::start_reader;
use oss_testkit::budget;

use crate::support::wildcard::{LINES, NODE, line, publish};
use crate::support::{budget_config, loaded, request, server_config};

const DELAY: Duration = Duration::from_millis(20);

// docs/specs/wildcard-field AC-6, AC-8
#[test]
fn a_cold_leading_wildcard_search_reads_the_trigram_pair_in_three_ranged_reads_and_a_warm_one_none()
{
    let shared: Arc<dyn BlobStore> = Arc::new(Emulator::new(256 << 20, 1));
    let wildcard_bytes = publish(&shared, "wildcard", "logs-w");
    let keyword_bytes = publish(&shared, "keyword", "logs-k");
    let store = loaded(Rounds::new(oss_blob::Shared::new(shared)));
    eprintln!("blob bytes: wildcard {wildcard_bytes}, keyword {keyword_bytes}");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, _service) =
        start_reader(listener, server_config(), store.clone(), "", NODE, &memory).expect("starts");
    let rounds = store.store();
    let search = || {
        let r = request(
            server.local_addr(),
            "POST",
            "/logs-w/_search",
            Some(br#"{"query":{"wildcard":{"line":"*checkout/42*"}},"size":0,"track_total_hits":true}"#),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        r.text()
    };
    // The same lines as a keyword: the cold term search a wildcard one is read against.
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let r = request(
        server.local_addr(),
        "POST",
        "/logs-k/_search",
        Some(br#"{"query":{"term":{"line":"nothing"}},"size":0}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    eprintln!(
        "keyword term search, cold: {} requests, {} round trips",
        rounds.meter().total() - before,
        rounds.depth()
    );
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    let text = search();
    let expect = (0..LINES)
        .filter(|i| line(*i).contains("checkout/42"))
        .count();
    assert!(
        text.contains(&format!(r#""total":{{"value":{expect},"relation":"eq"}}"#)),
        "brute force {expect}: {text}"
    );
    let detail = rounds.detail();
    budget::check(
        "search.wildcard.cold.requests",
        rounds.meter().total() - before,
        &detail,
    );
    budget::check(
        "search.wildcard.cold.round_trips",
        rounds.depth() as u64,
        &detail,
    );
    rounds.reset(DELAY);
    let before = rounds.meter().total();
    search();
    budget::check(
        "search.wildcard.warm.requests",
        rounds.meter().total() - before,
        &rounds.detail(),
    );
}
