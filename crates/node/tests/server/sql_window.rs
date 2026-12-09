//! docs/specs/sql-window: a SQL window function is one sorted search and an in-memory pass.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;

use oss_mem::MemoryBudget;
use oss_node::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// `people(name, age, city)` and the search bodies it was asked.
struct One(Arc<Mutex<Vec<Value>>>);

impl SqlBackend for One {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        Ok(json!({"properties": {
            "name": {"type": "keyword"}, "age": {"type": "integer"}, "city": {"type": "keyword"}}}))
    }

    fn search(&self, names: &[String], body: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.lock().expect("lock").push(body.clone());
        let docs = [
            json!({"name": "ann", "age": 30, "city": "x"}),
            json!({"name": "bob", "age": 30, "city": "x"}),
            json!({"name": "cy", "age": 40, "city": "y"}),
        ];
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

fn serve() -> (Server, Arc<Mutex<Vec<Value>>>) {
    let searches = Arc::new(Mutex::new(Vec::new()));
    let service = SqlService::new(
        Arc::new(One(Arc::clone(&searches))),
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

// docs/specs/sql-window AC-6
#[test]
fn a_window_is_one_sorted_search_and_answers_in_the_jdbc_shape() {
    let (server, searches) = serve();
    let (status, answer) = post(
        &server,
        "SELECT name, rank() OVER (PARTITION BY city ORDER BY age) AS r, count(*) OVER (PARTITION BY city) FROM people",
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["schema"][1]["name"], "r");
    assert_eq!(
        answer["schema"][2]["name"],
        "count(*) OVER (PARTITION BY city)"
    );
    assert_eq!(
        answer["datarows"],
        json!([["ann", 1, 2], ["bob", 1, 2], ["cy", 1, 1]])
    );
    let seen = searches.lock().expect("lock");
    assert_eq!(seen.len(), 1, "one search");
    assert_eq!(seen[0]["sort"][0]["city"]["order"], "asc");
    drop(seen);
    let (status, refused) = post(&server, "SELECT lag(age) OVER (ORDER BY age) FROM people");
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"]["type"], "ParserException");
    assert_eq!(
        searches.lock().expect("lock").len(),
        1,
        "a refusal runs no search"
    );
}
