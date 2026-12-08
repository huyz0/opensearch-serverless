//! docs/specs/sql-multi-index: `FROM a, b` is one search over the names and one merged mapping.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;

use oss_mem::MemoryBudget;
use oss_node::sql_route::{AllowAll, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

/// Two indices with a field each, and the names every search was asked over.
struct Two(Arc<Mutex<Vec<Vec<String>>>>, Mutex<Vec<String>>);

impl SqlBackend for Two {
    fn mapping(&self, name: &str) -> Result<Value, SqlFailure> {
        self.1.lock().expect("lock").push(name.to_owned());
        Ok(match name {
            "a" => json!({"properties": {"name": {"type": "keyword"}}}),
            _ => json!({"properties": {"name": {"type": "text"}, "n": {"type": "integer"}}}),
        })
    }

    fn search(&self, names: &[String], _: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.lock().expect("lock").push(names.to_vec());
        let hits = [json!({"name": "ann"}), json!({"name": "zed", "n": 7})]
            .into_iter()
            .map(|d| json!({"_index": "a", "_id": "1", "_score": null, "_source": d}))
            .collect::<Vec<_>>();
        Ok(
            json!({"hits": {"total": {"value": 2, "relation": "eq"}, "hits": hits}})
                .to_string()
                .into_bytes(),
        )
    }
}

type Seen = (Arc<Mutex<Vec<Vec<String>>>>, Arc<Two>);

fn serve() -> (Server, Seen) {
    let searches = Arc::new(Mutex::new(Vec::new()));
    let two = Arc::new(Two(Arc::clone(&searches), Mutex::new(Vec::new())));
    let backend: Arc<dyn SqlBackend> = Arc::clone(&two) as Arc<dyn SqlBackend>;
    let service = SqlService::new(
        backend,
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
    (server, (searches, two))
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

// docs/specs/sql-multi-index AC-2
#[test]
fn several_tables_are_one_search_and_a_merged_mapping_first_type_wins() {
    let (server, (searches, two)) = serve();
    let (status, answer) = post(&server, "SELECT name, n FROM a, b");
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["schema"][0]["type"], "keyword", "{answer}");
    assert_eq!(answer["schema"][1]["type"], "integer", "{answer}");
    assert_eq!(answer["datarows"], json!([["ann", null], ["zed", 7]]));
    assert_eq!(*searches.lock().expect("lock"), [["a", "b"]]);
    assert_eq!(
        *two.1.lock().expect("lock"),
        ["a", "b"],
        "one mapping read each"
    );
    let (status, refused) = post(&server, "SELECT name FROM a x, b");
    assert_eq!(status, 400, "{refused}");
    assert_eq!(
        searches.lock().expect("lock").len(),
        1,
        "a refusal runs no search"
    );
}
