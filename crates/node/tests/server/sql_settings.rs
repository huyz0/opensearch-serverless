//! docs/specs/sql-query-settings: the settings read and the refused write.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use oss_mem::MemoryBudget;
use oss_node::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// Five rows `n = 1..=5`, and a count of the searches run.
struct Five(Arc<AtomicUsize>);

impl SqlBackend for Five {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        Ok(json!({"properties": {"n": {"type": "long"}}}))
    }

    fn search(&self, _: &[String], _: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let hits: Vec<Value> = (1..=5)
            .map(|n| json!({"_index": "t", "_id": n.to_string(), "_score": null, "_source": {"n": n}}))
            .collect();
        Ok(
            json!({"hits": {"total": {"value": 5, "relation": "eq"}, "hits": hits}})
                .to_string()
                .into_bytes(),
        )
    }
}

fn serve() -> (Server, Arc<AtomicBool>, Arc<AtomicBool>) {
    let searches = Arc::new(AtomicUsize::new(0));
    let service = SqlService::new(
        Arc::new(Five(Arc::clone(&searches))),
        Arc::new(AllowAll),
        SqlLimits {
            enabled: true,
            ppl_enabled: true,
            size_limit: 200,
            max_request_bytes: 1 << 16,
            max_buckets: 10_000,
        },
    );
    let sql = Arc::new(AtomicBool::new(true));
    let ppl = Arc::new(AtomicBool::new(false));
    let service = service.with_live(Arc::clone(&sql), Arc::clone(&ppl));
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts");
    (server, sql, ppl)
}

// AC-1
#[test]
fn settings_read_the_live_switches_and_size_limit() {
    let (server, sql, _) = serve();
    let get = |server: &Server| {
        let r = support::request(
            server.local_addr(),
            "GET",
            "/_plugins/_query/settings",
            None,
        );
        (
            r.status,
            serde_json::from_slice::<Value>(&r.body).expect("json"),
        )
    };
    let want = |sql: bool| {
        json!({"persistent": {"plugins": {"sql": {"enabled": sql},
            "ppl": {"enabled": false}, "query": {"size_limit": 200}}}, "transient": {}})
    };
    assert_eq!(get(&server), (200, want(true)));
    sql.store(false, Ordering::Relaxed);
    assert_eq!(get(&server), (200, want(false)));
    server.shutdown();
}

// docs/specs/sql-stats AC-1
#[test]
fn stats_count_statements_by_outcome() {
    let (server, sql, _) = serve();
    let stats = |path: &str| {
        let r = support::request(server.local_addr(), "GET", path, None);
        assert_eq!(r.status, 200);
        serde_json::from_slice::<Value>(&r.body).expect("json")
    };
    let zero = json!({"failed_request_count_cb": 0, "failed_request_count_cuserr": 0,
        "circuit_breaker": 0, "request_total": 0, "request_count": 0,
        "failed_request_count_syserr": 0});
    assert_eq!(stats("/_plugins/_sql/stats"), zero);
    let post = |body: &str| {
        support::request(
            server.local_addr(),
            "POST",
            "/_plugins/_sql",
            Some(body.as_bytes()),
        )
        .status
    };
    assert_eq!(post(r#"{"query":"select n from t"}"#), 200);
    assert_eq!(post(r#"{"query":"selec"}"#), 400);
    let want = json!({"failed_request_count_cb": 0, "failed_request_count_cuserr": 1,
        "circuit_breaker": 0, "request_total": 2, "request_count": 2,
        "failed_request_count_syserr": 0});
    assert_eq!(stats("/_plugins/_sql/stats"), want);
    assert_eq!(stats("/_opendistro/_sql/stats"), want);
    sql.store(false, Ordering::Relaxed);
    server.shutdown();
}
