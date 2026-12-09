//! docs/specs/wildcard-field AC-6 over a real S3 implementation, when
//! `RUSTFS_BIN` names one: the client's own meter counts the requests and the
//! round trips of a cold pattern search and a cold term search over the same
//! lines. Evidence, not a gate: RustFS timing is provisional.

#![cfg(all(feature = "reader", feature = "writer"))]
#![allow(clippy::print_stderr, clippy::disallowed_methods)]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::{BlobStore, Credentials, PooledStore, S3Config, S3Op, S3Store, Shared};
use oss_mem::{BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_node::search::start_reader;

use crate::rustfs_rig::{self, RUSTFS_ACCESS, RUSTFS_SECRET};
use crate::support::wildcard::{LINES, NODE, line, publish};
use crate::support::{budget_config, request, server_config};

fn counts(store: &dyn BlobStore) -> [u64; 7] {
    S3Op::ALL.map(|op| store.meter().count(op))
}

#[test]
fn a_cold_pattern_search_over_rustfs_makes_the_requests_the_emulator_counts() {
    let Some((_server, endpoint)) = rustfs_rig::start("wildcard") else {
        eprintln!("skipped: RUSTFS_BIN is not set");
        return;
    };
    let s3 = S3Store::new(S3Config::new(
        &endpoint,
        "wildcard",
        "us-east-1",
        Credentials::new(RUSTFS_ACCESS, RUSTFS_SECRET),
    ))
    .expect("store");
    let shared: Arc<dyn BlobStore> = Arc::new(s3);
    let wildcard = publish(&shared, "wildcard", "logs-w");
    let keyword = publish(&shared, "keyword", "logs-k");
    eprintln!("published bytes: wildcard {wildcard}, keyword {keyword}");
    let config = oss_mem::BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, 16 << 20)
        .expect("fits");
    let buffers = {
        let budget = MemoryBudget::new(&config);
        BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 16).expect("buffers")
    };
    let store = Arc::new(PooledStore::new(Shared::new(Arc::clone(&shared)), buffers));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let memory = MemoryBudget::new(&budget_config());
    let (server, _service) = start_reader(
        listener,
        server_config(),
        Arc::clone(&store),
        "",
        NODE,
        &memory,
    )
    .expect("starts");
    let expect = (0..LINES)
        .filter(|i| line(*i).contains("checkout/42"))
        .count();
    for (index, query) in [
        ("logs-k", r#"{"term":{"line":"nothing"}}"#),
        ("logs-w", r#"{"wildcard":{"line":"*checkout/42*"}}"#),
        ("logs-w", r#"{"wildcard":{"line":"*checkout/42*"}}"#),
    ] {
        let before = counts(shared.as_ref());
        let started = Instant::now();
        let body = format!(r#"{{"query":{query},"size":0,"track_total_hits":true}}"#);
        let r = request(
            server.local_addr(),
            "POST",
            &format!("/{index}/_search"),
            Some(body.as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        if index == "logs-w" {
            assert!(
                r.text()
                    .contains(&format!(r#""total":{{"value":{expect},"#)),
                "brute force {expect}: {}",
                r.text()
            );
        }
        let after = counts(shared.as_ref());
        let delta: Vec<String> = S3Op::ALL
            .iter()
            .zip(after.iter().zip(before.iter()))
            .filter(|(_, (a, b))| a > b)
            .map(|(op, (a, b))| format!("{op:?}={}", a - b))
            .collect();
        eprintln!(
            "{index} {query}: {:?} {}",
            started.elapsed(),
            delta.join(" ")
        );
    }
}
