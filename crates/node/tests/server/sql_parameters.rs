//! docs/specs/sql-parameters: the request `parameters` bind the `?` placeholders, in a page cursor too.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;

use oss_mem::MemoryBudget;
use oss_node::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// `people(name, age)` and the search bodies it was asked.
struct One(Arc<Mutex<Vec<Value>>>);

impl SqlBackend for One {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        Ok(json!({"properties": {"name": {"type": "keyword"}, "age": {"type": "integer"}}}))
    }

    fn search(&self, names: &[String], body: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.lock().expect("lock").push(body.clone());
        let hits: Vec<Value> = [("ann", 30), ("bob", 31), ("cy", 32)]
            .iter()
            .map(|(n, a)| json!({"_index": names[0], "_id": n, "_score": null, "_source": {"name": n, "age": a}}))
            .collect();
        Ok(
            json!({"hits": {"total": {"value": 3, "relation": "eq"}, "hits": hits}})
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

fn post(server: &Server, path: &str, body: &Value) -> (u16, Value) {
    let r = support::request(
        server.local_addr(),
        "POST",
        path,
        Some(body.to_string().as_bytes()),
    );
    (
        r.status,
        serde_json::from_str(&r.text()).unwrap_or(Value::Null),
    )
}

// docs/specs/sql-parameters AC-2, AC-3
#[test]
fn parameters_bind_into_the_search_and_refusals_run_no_search() {
    let (server, searches) = serve();
    let sql = "SELECT name FROM people WHERE age > ? AND name <> ?";
    let (status, ok) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": sql, "parameters": [
            {"type": "integer", "value": 30}, {"type": "string", "value": "x"}]}),
    );
    assert_eq!(status, 200, "{ok}");
    let literal = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT name FROM people WHERE age > 30 AND name <> 'x'"}),
    );
    assert_eq!(literal.1["datarows"], ok["datarows"]);
    let seen = searches.lock().expect("lock").clone();
    assert_eq!(seen[0], seen[1], "the same search as the literal statement");
    for (body, code, word) in [
        (
            json!({"query": sql, "parameters": [{"type": "integer", "value": 1}]}),
            500,
            "parameter number 1",
        ),
        (
            json!({"query": sql, "parameters": []}),
            500,
            "parameter number 0",
        ),
        (
            json!({"query": sql, "parameters": [{"type": "timestamp", "value": "x"}]}),
            400,
            "Unsupported parameter type",
        ),
        (
            json!({"query": sql, "parameters": {"a": 1}}),
            400,
            "Failed to parse",
        ),
    ] {
        let (status, err) = post(&server, "/_plugins/_sql", &body);
        assert_eq!(status, code, "{err}");
        assert!(
            err["error"]["details"]
                .as_str()
                .unwrap_or("")
                .contains(word),
            "{err}"
        );
    }
    assert_eq!(
        searches.lock().expect("lock").len(),
        2,
        "a refusal runs no search"
    );
    let (status, ppl) = post(
        &server,
        "/_plugins/_ppl",
        &json!({"query": "source=people", "parameters": [{"type": "integer", "value": 1}]}),
    );
    assert_eq!(status, 400, "{ppl}");
}

// docs/specs/sql-parameters AC-4
#[test]
fn a_cursor_keeps_the_parameters_of_its_statement() {
    let (server, _) = serve();
    let (status, first) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT name FROM people WHERE age > ?", "fetch_size": 1,
            "parameters": [{"type": "integer", "value": 0}]}),
    );
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["datarows"], json!([["ann"]]));
    let cursor = first["cursor"].as_str().expect("a cursor").to_owned();
    let (status, next) = post(&server, "/_plugins/_sql", &json!({"cursor": cursor}));
    assert_eq!(status, 200, "{next}");
    assert_eq!(next["datarows"], json!([["bob"]]));
}

// docs/specs/sql-filter AC-2, AC-3, AC-4
#[test]
fn a_filter_is_part_of_the_search_of_a_statement_that_reads_rows() {
    let (server, searches) = serve();
    let filter = json!({"range": {"age": {"gt": 28}}});
    let (status, ok) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT name FROM people", "filter": filter}),
    );
    assert_eq!(status, 200, "{ok}");
    assert_eq!(
        searches.lock().expect("lock")[0]["query"],
        json!({"bool": {"filter": [filter]}})
    );
    // an aggregate is left as stock leaves it
    // (this backend answers hits only, so the answer is not read; the search is)
    post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT count(*) FROM people", "filter": filter}),
    );
    assert!(searches.lock().expect("lock")[1].get("query").is_none());
    // a join and PPL refuse it, and a cursor keeps it
    for (path, query) in [
        (
            "/_plugins/_sql",
            "SELECT a.name FROM people a JOIN people b ON a.name = b.name",
        ),
        ("/_plugins/_ppl", "source=people"),
    ] {
        let (status, err) = post(&server, path, &json!({"query": query, "filter": filter}));
        assert_eq!(status, 400, "{path}: {err}");
    }
    assert_eq!(
        searches.lock().expect("lock").len(),
        2,
        "a refusal runs no search"
    );
    let (_, first) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT name FROM people", "filter": filter, "fetch_size": 1}),
    );
    let cursor = first["cursor"].as_str().expect("a cursor").to_owned();
    let (status, _) = post(&server, "/_plugins/_sql", &json!({"cursor": cursor}));
    assert_eq!(status, 200);
    let seen = searches.lock().expect("lock").clone();
    assert_eq!(
        seen[2]["query"], seen[3]["query"],
        "the next page searches with the filter"
    );
}
