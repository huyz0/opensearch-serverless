//! docs/specs/sql-cursors: `fetch_size` pages a SQL result, each page is the statement run
//! again, and `_sql/close` frees nothing because a cursor holds nothing on the node.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

fn serve() -> (Server, Arc<AtomicUsize>) {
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

fn ns(v: &Value) -> Vec<i64> {
    v["datarows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| r[0].as_i64().expect("a long"))
        .collect()
}

// AC-1, AC-2, AC-3
#[test]
fn fetch_size_pages_the_result_and_the_last_page_has_no_cursor() {
    let (server, searches) = serve();
    let (status, first) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 2}),
    );
    assert_eq!(status, 200, "{first}");
    assert_eq!(ns(&first), [1, 2]);
    assert_eq!(
        (first["size"].as_u64(), first["total"].as_u64()),
        (Some(2), Some(2))
    );
    let mut cursor = first["cursor"].as_str().expect("a cursor").to_owned();
    let mut got = ns(&first);
    let mut pages = 1;
    loop {
        let (status, page) = post(&server, "/_plugins/_sql", &json!({"cursor": cursor}));
        assert_eq!(status, 200, "{page}");
        got.extend(ns(&page));
        pages += 1;
        match page["cursor"].as_str() {
            Some(next) => next.clone_into(&mut cursor),
            None => break,
        }
    }
    assert_eq!((got, pages), (vec![1, 2, 3, 4, 5], 3));
    // One search a page, and nothing kept on the node.
    assert_eq!(searches.load(Ordering::SeqCst), 3);
    // A result that fits one page has no cursor, and no fetch_size gives the whole result.
    for body in [
        json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 5}),
        json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 50}),
        json!({"query": "SELECT n FROM t ORDER BY n"}),
        json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 0}),
    ] {
        let (_, v) = post(&server, "/_plugins/_sql", &body);
        assert_eq!(ns(&v).len(), 5, "{body}");
        assert!(v.get("cursor").is_none(), "{body}");
    }
    server.shutdown();
}

// AC-4
#[test]
fn a_bad_cursor_or_fetch_size_is_400_and_close_answers_for_a_good_one() {
    let (server, searches) = serve();
    for body in [
        json!({"cursor": "nope"}),
        json!({"cursor": "d:zz"}),
        json!({"cursor": "d:7b7d"}),
        json!({"query": "SELECT n FROM t", "fetch_size": -1}),
        json!({"query": "SELECT n FROM t", "fetch_size": "x"}),
    ] {
        let (status, v) = post(&server, "/_plugins/_sql", &body);
        assert_eq!(status, 400, "{body}: {v}");
    }
    assert_eq!(
        searches.load(Ordering::SeqCst),
        0,
        "a refusal runs no search"
    );
    let (_, first) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 2}),
    );
    let cursor = first["cursor"].clone();
    let (status, v) = post(&server, "/_plugins/_sql/close", &json!({"cursor": cursor}));
    assert_eq!((status, v), (200, json!({"succeeded": true})));
    let (status, _) = post(&server, "/_plugins/_sql/close", &json!({"cursor": "bad"}));
    assert_eq!(status, 400);
    // A closed cursor still reads: nothing was held to free.
    let (status, again) = post(&server, "/_plugins/_sql", &json!({"cursor": cursor}));
    assert_eq!((status, ns(&again)), (200, vec![3, 4]));
    server.shutdown();
}

// AC-5
#[test]
fn fetch_size_is_ignored_outside_jdbc_sql() {
    let (server, _) = serve();
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/_sql?format=csv",
        Some(
            json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 2})
                .to_string()
                .as_bytes(),
        ),
    );
    assert_eq!(r.text().lines().count(), 6, "a header and every row");
    let (status, v) = post(
        &server,
        "/_plugins/_ppl",
        &json!({"query": "source=t | fields n", "fetch_size": 2}),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(ns(&v).len(), 5);
    assert!(v.get("cursor").is_none());
    server.shutdown();
}

// AC-5
#[test]
fn a_cursor_outside_jdbc_sql_is_400() {
    let (server, searches) = serve();
    let (_, first) = post(
        &server,
        "/_plugins/_sql",
        &json!({"query": "SELECT n FROM t ORDER BY n", "fetch_size": 2}),
    );
    let body = json!({"cursor": first["cursor"].clone()}).to_string();
    for path in [
        "/_plugins/_sql?format=csv",
        "/_plugins/_ppl",
        "/_plugins/_sql/_explain",
    ] {
        let r = support::request(server.local_addr(), "POST", path, Some(body.as_bytes()));
        assert_eq!(r.status, 400, "{path}");
    }
    assert_eq!(
        searches.load(Ordering::SeqCst),
        1,
        "only the first page searched"
    );
    server.shutdown();
}

// docs/specs/sql-body-keys AC-1
#[test]
fn a_filter_or_parameters_in_the_body_are_refused_not_ignored() {
    let (server, searches) = serve();
    for (key, value) in [
        ("filter", json!({"term": {"n": 1}})),
        ("parameters", json!([{"type": "long", "value": 1}])),
    ] {
        let (status, reply) = post(
            &server,
            "/_plugins/_sql",
            &json!({"query": "SELECT n FROM t", key: value}),
        );
        assert_eq!(status, 400, "{key}: {reply}");
        assert!(reply.to_string().contains(key), "{key}: {reply}");
    }
    assert_eq!(
        searches.load(Ordering::SeqCst),
        0,
        "a refusal runs no search"
    );
    // Empty and null forms of the keys stock treats as absent still run.
    for extra in [json!({"parameters": []}), json!({"filter": null})] {
        let mut body = json!({"query": "SELECT n FROM t"});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, reply) = post(&server, "/_plugins/_sql", &body);
        assert_eq!(status, 200, "{reply}");
    }
}
