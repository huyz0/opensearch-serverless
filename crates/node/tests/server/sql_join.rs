//! docs/specs/sql-join: a SQL `JOIN` answers over two searches, one a side, and the node
//! keeps nothing between them.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_mem::MemoryBudget;
use oss_node::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// `people(name, k)` and `orders(n, k)`, and a count of the searches run.
struct Two(Arc<AtomicUsize>);

impl SqlBackend for Two {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        Ok(json!({"properties": {
            "name": {"type": "keyword"}, "n": {"type": "integer"}, "k": {"type": "keyword"}}}))
    }

    fn search(&self, names: &[String], _: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let docs = if names[0] == "people" {
            vec![
                json!({"name": "ann", "k": "1"}),
                json!({"name": "cy", "k": "9"}),
            ]
        } else {
            vec![json!({"n": 10, "k": "1"}), json!({"n": 20, "k": "1"})]
        };
        let hits: Vec<Value> = docs
            .into_iter()
            .enumerate()
            .map(|(i, d)| json!({"_index": names[0], "_id": i.to_string(), "_score": null, "_source": d}))
            .collect();
        Ok(
            json!({"hits": {"total": {"value": hits.len(), "relation": "eq"}, "hits": hits}})
                .to_string()
                .into_bytes(),
        )
    }
}

fn serve() -> (Server, Arc<AtomicUsize>) {
    let searches = Arc::new(AtomicUsize::new(0));
    let service = SqlService::new(
        Arc::new(Two(Arc::clone(&searches))),
        Arc::new(AllowAll),
        SqlLimits {
            enabled: true,
            ppl_enabled: true,
            size_limit: 200,
            max_request_bytes: 1 << 16,
            max_buckets: 10_000,
        },
    );
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts");
    (server, searches)
}

fn post(server: &Server, query: &str) -> (u16, Value) {
    let body = json!({"query": query});
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/_sql",
        Some(body.to_string().as_bytes()),
    );
    (
        r.status,
        serde_json::from_str(&r.text()).unwrap_or(Value::Null),
    )
}

// docs/specs/sql-join AC-5
#[test]
fn a_join_is_two_searches_and_answers_in_the_jdbc_shape() {
    let (server, searches) = serve();
    let (status, answer) = post(
        &server,
        "SELECT a.name, b.n FROM people a LEFT JOIN orders b ON a.k = b.k",
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["schema"][0]["name"], "a.name");
    assert_eq!(answer["schema"][1]["name"], "b.n");
    assert_eq!(
        answer["datarows"],
        json!([["ann", 10], ["ann", 20], ["cy", null]])
    );
    assert_eq!(searches.load(Ordering::SeqCst), 2, "one search a side");
    let (status, sorted) = post(
        &server,
        "SELECT a.name, b.n FROM people a JOIN orders b ON a.k = b.k WHERE b.n > 5 ORDER BY b.n DESC",
    );
    assert_eq!(status, 200, "{sorted}");
    assert_eq!(sorted["datarows"], json!([["ann", 20], ["ann", 10]]));
    assert_eq!(
        searches.load(Ordering::SeqCst),
        4,
        "still one search a side"
    );
    let (status, refused) = post(
        &server,
        "SELECT a.name FROM people a JOIN orders b ON a.k = b.k GROUP BY a.name",
    );
    assert_eq!(status, 400, "{refused}");
    assert_eq!(
        searches.load(Ordering::SeqCst),
        4,
        "a refusal runs no search"
    );
}
