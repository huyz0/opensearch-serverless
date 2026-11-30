//! docs/specs/ppl-dedup AC-4: `dedup` over a built index keeps one row per value.

use serde_json::{Value, json};

use crate::sql_where::fresh;
use crate::support::request;

#[test]
fn dedup_returns_one_row_per_tag_with_the_first_documents_n() {
    let (_store, _reader, server) = fresh();
    let body = json!({"query": "source=nest | dedup tag | fields tag, n"}).to_string();
    let r = request(
        server.local_addr(),
        "POST",
        "/_plugins/_ppl",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let v: Value = serde_json::from_str(&r.text()).expect("json");
    let mut rows: Vec<(String, i64)> = v["datarows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| {
            (
                r[0].as_str().expect("tag").to_owned(),
                r[1].as_i64().expect("n"),
            )
        })
        .collect();
    rows.sort();
    assert_eq!(rows.len(), 16, "{v}");
    let mut tags: Vec<&str> = rows.iter().map(|(t, _)| t.as_str()).collect();
    tags.dedup();
    assert_eq!(tags.len(), 16);
    for (t, n) in &rows {
        let k: i64 = t[1..].parse().expect("t<k>");
        assert_eq!(*n % 16, k, "{t} {n}");
    }
}

#[test]
fn a_window_command_counts_the_rows_of_a_built_index_in_order() {
    let (_store, _reader, server) = fresh();
    let body = json!({"query": "source=nest | streamstats count() as c | fields n, c"}).to_string();
    let r = request(
        server.local_addr(),
        "POST",
        "/_plugins/_ppl",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let v: Value = serde_json::from_str(&r.text()).expect("json");
    let rows = v["datarows"].as_array().expect("rows");
    assert_eq!(rows.len(), 40, "{v}");
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row[1].as_i64(),
            Some(i64::try_from(i).expect("small") + 1),
            "{row}"
        );
    }
}

#[test]
fn a_ppl_describe_lists_the_columns_of_a_built_index_with_ppl_types() {
    let (_store, _reader, server) = fresh();
    let body = json!({"query": "describe nest"}).to_string();
    let r = request(
        server.local_addr(),
        "POST",
        "/_plugins/_ppl",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let v: Value = serde_json::from_str(&r.text()).expect("json");
    let rows = v["datarows"].as_array().expect("rows");
    assert!(!rows.is_empty(), "{v}");
    assert!(rows.iter().all(|row| row[2] == "nest"), "{v}");
    assert_eq!(rows[0][16], 0, "{v}");
}
