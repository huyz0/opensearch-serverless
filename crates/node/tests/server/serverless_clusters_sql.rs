//! docs/specs/serverless-clusters, SQL and PPL: a statement is placed by the
//! tables it reads, run by the cluster that holds them all, and refused when
//! they span clusters.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

const ELSEWHERE: &str = "the request names indices that another serverless cluster holds";

fn expect(reply: (u16, String), status: u16) -> String {
    assert_eq!(reply.0, status, "{}", reply.1);
    reply.1
}

fn sql(query: &str) -> String {
    serde_json::json!({ "query": query }).to_string()
}

// AC-21
#[test]
fn a_statement_runs_where_its_tables_are_held() {
    let (dir_a, dir_b) = (TempDir::new("sql-a"), TempDir::new("sql-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    for (index, word, id) in [
        ("tenant-42_x", "here", 1),
        ("globex_x", "there", 1),
        ("globex_x", "there", 2),
    ] {
        let doc = format!(r#"{{"w":"{word}","n":1}}"#);
        let path = format!("/{index}/_doc/{id}?refresh=true");
        expect(send(&a, "PUT", &path, Some(&doc)), 201);
    }
    // Another cluster's table is read there.
    let q = sql("SELECT w FROM globex_x");
    let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&q)), 200);
    assert!(text.contains("there"), "{text}");
    let q = sql("SELECT w FROM `tenant-42_x`");
    let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&q)), 200);
    assert!(text.contains("here"), "{text}");
    let q = sql("source=globex_x | fields w");
    let text = expect(send(&a, "POST", "/_plugins/_ppl", Some(&q)), 200);
    assert!(text.contains("there"), "{text}");
    let q = sql("describe globex_x");
    let text = expect(send(&a, "POST", "/_plugins/_ppl", Some(&q)), 200);
    assert!(text.contains("\"w\""), "{text}");
    // A cursor carries its statement, so its next page is placed again.
    let q = serde_json::json!({"query": "SELECT w FROM globex_x", "fetch_size": 1}).to_string();
    let text = expect(
        send(&a, "POST", "/_plugins/_sql?format=jdbc", Some(&q)),
        200,
    );
    let first: serde_json::Value = serde_json::from_str(&text).expect("json");
    let cursor = first["cursor"].as_str().expect("a cursor").to_owned();
    let next = serde_json::json!({ "cursor": cursor }).to_string();
    let text = expect(
        send(&a, "POST", "/_plugins/_sql?format=jdbc", Some(&next)),
        200,
    );
    assert!(text.contains("there"), "{text}");
    // Explain and a one-table describe run there too.
    let q = sql("SELECT w FROM globex_x");
    expect(send(&a, "POST", "/_plugins/_sql/_explain", Some(&q)), 200);
    let q = sql("DESCRIBE TABLES LIKE globex_x");
    let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&q)), 200);
    assert!(text.contains("globex_x"), "{text}");
    // A pattern lists this cluster's names; a statement that does not
    // parse is answered here.
    let q = sql("DESCRIBE TABLES LIKE globex%");
    let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&q)), 200);
    assert!(!text.contains("globex_x"), "{text}");
    let q = sql("SELECT FROM WHERE");
    let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&q)), 400);
    assert!(!text.contains(ELSEWHERE), "{text}");
    // Tables of two clusters are refused.
    for q in [
        "SELECT w FROM `tenant-42_x`, globex_x",
        "SELECT l.w FROM `tenant-42_x` l JOIN globex_x r ON l.n = r.n",
    ] {
        let text = expect(send(&a, "POST", "/_plugins/_sql", Some(&sql(q))), 400);
        assert!(text.contains(ELSEWHERE), "{q}: {text}");
    }
    let q = sql("source=`tenant-42_x` | join left = l right = r ON l.n = r.n globex_x");
    let text = expect(send(&a, "POST", "/_plugins/_ppl", Some(&q)), 400);
    assert!(text.contains(ELSEWHERE), "{text}");
}
