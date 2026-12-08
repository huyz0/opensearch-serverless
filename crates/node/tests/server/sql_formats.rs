//! docs/specs/sql-formats: the text formats, the `sanitize` parameter and the formats a path accepts.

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

fn post(server: &Server, path: &str, query: &str) -> (u16, String) {
    let body = json!({"query": query});
    let r = support::request(
        server.local_addr(),
        "POST",
        path,
        Some(body.to_string().as_bytes()),
    );
    (r.status, r.text())
}

// docs/specs/sql-formats AC-2
#[test]
fn csv_and_raw_answer_with_a_header_and_sanitize_false_keeps_formulas() {
    let (server, _) = serve();
    let sql = "SELECT name, age FROM people ORDER BY name";
    let (status, csv) = post(&server, "/_plugins/_sql?format=CSV", sql);
    assert_eq!(
        (status, csv.as_str()),
        (200, "name,age\nann,30\nbob,30\ncy,40\n")
    );
    let (_, raw) = post(&server, "/_plugins/_sql?format=raw", sql);
    assert_eq!(raw, "name|age\nann|30\nbob|30\ncy|40\n");
    let neg = "SELECT age - 31 AS d FROM people";
    let (_, kept) = post(&server, "/_plugins/_sql?format=csv", neg);
    assert!(kept.contains("'-1"), "{kept}");
    for off in ["sanitize=false", "sanitize=maybe", "sanitize="] {
        let (_, plain) = post(&server, &format!("/_plugins/_sql?format=csv&{off}"), neg);
        assert!(
            plain.contains("\n-1\n") && !plain.contains('\''),
            "{off}: {plain}"
        );
    }
    let (_, on) = post(&server, "/_plugins/_sql?format=csv&sanitize=TRUE", neg);
    assert!(on.contains("'-1"), "{on}");
}

// docs/specs/sql-formats AC-3
#[test]
fn an_unknown_format_is_the_plugins_error_and_viz_is_ppl_only() {
    let (server, searches) = serve();
    let (status, body) = post(
        &server,
        "/_plugins/_sql?format=json",
        "SELECT name FROM people",
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["type"], "IllegalArgumentException");
    assert_eq!(
        v["error"]["details"],
        "Failed to create executor due to unknown response format: json"
    );
    let (status, _) = post(
        &server,
        "/_plugins/_sql?format=viz",
        "SELECT name FROM people",
    );
    assert_eq!(status, 400);
    let (status, body) = post(
        &server,
        "/_plugins/_ppl?format=table",
        "source=people | fields name",
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["type"], "illegal_argument_exception");
    assert_eq!(
        v["error"]["reason"],
        "Failed to create executor due to unknown response format: table"
    );
    assert_eq!(
        searches.lock().expect("lock").len(),
        0,
        "a refusal runs no search"
    );
}

// docs/specs/sql-formats AC-4
#[test]
fn ppl_viz_lists_each_column() {
    let (server, _) = serve();
    let (status, body) = post(
        &server,
        "/_plugins/_ppl?format=VIZ",
        "source=people | fields name, age",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        r#"{"data":{"name":["ann","bob","cy"],"age":[30,30,40]},"metadata":{"fields":[{"name":"name","type":"keyword"},{"name":"age","type":"integer"}]},"size":3,"status":200}"#
    );
}
