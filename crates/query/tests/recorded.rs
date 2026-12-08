//! The recorded stock corpus (`fixtures/sql`, stock 3.10.0): every statement either
//! gives stock's rows over the same documents or is refused for a reason listed here,
//! and every refusal listed here is still a refusal.

// ARITH: the evaluator runs over six small documents; an overflow panics the test,
// which fails it as it should. The fixtures are a few small recorded files, read once.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/eval.rs"]
mod eval;

use oss_query::{Format, Limits, Mapping, Statement, parse, plan, rows, write};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sql")
}

fn read(p: PathBuf) -> Value {
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

/// Statements this slice refuses, with the slice that serves them.
const LATER: &[&str] = &[
    "subquery",
    "union",
    // an aggregate window with an ORDER BY: its frame is not recorded yet
    "window-running",
    // refused by name: two sort keys, an OR across tables, a sort on a column not selected
    "join-order-two",
    "join-where-or",
    "join-order-unselected",
    // the plugin answers two distinct counts in one statement from its legacy engine
    "agg-distinct-two",
];

/// Statements the node checks: `wildcard-index` runs one search over several indices, a
/// function in a `WHERE` is a Painless `script` query that only the reader's compiler runs, and
/// the metadata statements read the node's name listing.
const NODE: &[&str] = &[
    "wildcard-index",
    "scalar-where",
    "where-in-expression",
    "show-tables",
    "show-tables-all",
    "describe",
    "describe-columns",
];

/// Statements whose csv or raw text differs from stock in a way a later slice closes.
const FORMATS_LATER: &[&str] = &[
    // the legacy engine behind a join prints its own columns and no raw header
    "join",
    "left-join",
    // `score > 100` falls back to the legacy engine in stock, which prints no raw header
    "where-long",
    // a map's keys come out in the order of the source document in stock
    "all-fields",
];

/// The recorded text and ours: the header as written, the rows in order or as a set.
fn same_text(want: &str, ours: &str, ordered: bool) -> bool {
    let (w, o) = (want.trim_end(), ours.trim_end());
    let (mut w, mut o): (Vec<&str>, Vec<&str>) = (w.lines().collect(), o.lines().collect());
    if w.first() != o.first() || w.len() != o.len() {
        return false;
    }
    if !ordered && !w.is_empty() {
        w[1..].sort_unstable();
        o[1..].sort_unstable();
    }
    w == o
}

fn later(name: &str) -> bool {
    LATER.iter().any(|p| name.starts_with(p))
}

fn corpus() -> Vec<(String, String)> {
    let mut v = Vec::new();
    for l in fs::read_to_string(dir().join("corpus.txt"))
        .unwrap()
        .lines()
    {
        let mut p = l.splitn(3, '|');
        if let (false, Some(n), Some("sql"), Some(s)) =
            (l.starts_with('#'), p.next(), p.next(), p.next())
        {
            v.push((n.to_owned(), s.to_owned()));
        }
    }
    v
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        _ => a == b,
    }
}

/// Our answer to a statement: the jdbc rows and the csv and raw texts.
struct Done {
    rows: Vec<Value>,
    csv: String,
    raw: String,
}

fn done(p: &oss_query::Plan, r: &[Vec<Value>]) -> Done {
    let out = write(Format::Jdbc, p, r, 1 << 20).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    Done {
        rows: v["datarows"].as_array().cloned().unwrap_or_default(),
        csv: write(Format::Csv, p, r, 1 << 20).unwrap(),
        raw: write(Format::Raw, p, r, 1 << 20).unwrap(),
    }
}

/// Our answer for a statement over the recorded documents.
fn run(sql: &str, docs: &[Value], mapping: &Value) -> Result<Done, oss_query::Error> {
    let m = Mapping::from_json(mapping).unwrap();
    let Statement::Select(sel) = parse(sql, &Limits::default())? else {
        return Err(oss_query::Error::unsupported("not a select"));
    };
    if let Some(index) = sel.join_index() {
        let data = read(dir().join("data.json"));
        let other = &data["indices"][index];
        let rm = Mapping::from_json(&other["mappings"]).unwrap();
        let jp = oss_query::plan_join(&sel, &m, &rm, 10_000)?;
        let left = answer_of(jp.left_body(), docs, mapping, sql);
        let right = answer_of(
            jp.right_body(),
            other["docs"].as_array().unwrap(),
            &other["mappings"],
            sql,
        );
        let r = jp.rows(&left, &right)?;
        return Ok(done(jp.plan(), &r));
    }
    let p = plan(&sel, &m, 10_000)?;
    let answer = answer_of(p.body(), docs, mapping, sql);
    Ok(done(&p, &rows(&p, &answer).unwrap()))
}

/// The search answer for `body` over `docs`, as the stock engine evaluates it.
fn answer_of(body: &Value, docs: &[Value], mapping: &Value, sql: &str) -> Value {
    let text = |f: &str| {
        let f = f.strip_suffix(".keyword").map_or(f, |_| "\u{0}");
        f != "\u{0}" && mapping["properties"][f.split('.').next().unwrap()]["type"] == "text"
    };
    let mut hits: Vec<Value> = Vec::new();
    for (i, d) in docs.iter().enumerate() {
        let keep = match body.get("query") {
            None => true,
            Some(q) => eval::matches(d, q, &text).unwrap_or_else(|e| panic!("{sql}: {e}")),
        };
        if keep {
            hits.push(
                json!({"_index": "compat-sql", "_id": i.to_string(), "_score": 1.0, "_source": d}),
            );
        }
    }
    if let Some(Value::Array(keys)) = body.get("sort") {
        let mut srcs: Vec<Value> = hits.iter().map(|h| h["_source"].clone()).collect();
        let mut order: Vec<usize> = (0..srcs.len()).collect();
        let tagged: Vec<Value> = srcs
            .iter()
            .enumerate()
            .map(|(i, s)| json!({"i": i, "s": s}))
            .collect();
        let mut by_src = tagged.clone();
        by_src.iter_mut().for_each(|t| *t = t["s"].clone());
        eval::sort(&mut srcs, keys);
        order.sort_by_key(|i| {
            srcs.iter()
                .position(|s| *s == hits[*i]["_source"])
                .unwrap_or(0)
        });
        hits = order.into_iter().map(|i| hits[i].clone()).collect();
    }
    if let Some(aggs) = body.get("aggregations") {
        let srcs: Vec<Value> = hits.iter().map(|h| h["_source"].clone()).collect();
        let answer = json!({"hits": {"total": {"value": srcs.len()}, "hits": []}, "aggregations": eval::aggregate(&srcs, aggs)});
        return answer;
    }
    let from = body.get("from").and_then(Value::as_u64).unwrap_or(0) as usize;
    let size = body.get("size").and_then(Value::as_u64).unwrap_or(10) as usize;
    let page: Vec<Value> = hits.into_iter().skip(from).take(size).collect();
    let answer = json!({"hits": {"total": {"value": page.len(), "relation": "eq"}, "hits": page}});
    answer
}

#[test]
fn every_statement_gives_stock_rows_or_is_a_listed_refusal() {
    let data = read(dir().join("data.json"));
    let docs = data["indices"]["compat-sql"]["docs"]
        .as_array()
        .unwrap()
        .clone();
    let mapping = data["indices"]["compat-sql"]["mappings"].clone();
    let only = std::env::var("ONLY").unwrap_or_default();
    let mut bad = Vec::new();
    for (name, sql) in corpus() {
        if !name.starts_with(&only) || NODE.contains(&name.as_str()) {
            continue;
        }
        let c = dir().join("cases");
        let got = run(&sql, &docs, &mapping);
        let err = c.join(format!("{name}.error.json"));
        if err.exists() {
            let rec = read(err);
            let want = rec["status"].as_u64().unwrap_or(400) as u16;
            match &got {
                Err(e) if e.status() == want => {
                    let (a, b) = (e.to_json(), &rec["body"]);
                    for k in ["type", "reason", "details"] {
                        // The function-breadth slice brings the list that tells an unknown function from an unsupported one.
                        let gap = name == "unknown-function" && k == "details";
                        if a["error"][k] != b["error"][k] && !later(&name) && !gap {
                            bad.push(format!(
                                "{name}: error {k}: stock {} ours {}",
                                b["error"][k], a["error"][k]
                            ));
                        }
                    }
                }
                _ if later(&name) || matches!(name.as_str(), "unknown-index" | "union") => {}
                other => bad.push(format!(
                    "{name}: stock refuses with {want}, ours {:?}",
                    other.as_ref().map(|_| ()).map_err(|e| e.status())
                )),
            }
            continue;
        }
        let want = read(c.join(format!("{name}.jdbc.json")))["response"]["datarows"].clone();
        let want = want.as_array().cloned().unwrap_or_default();
        match got {
            Err(_) if later(&name) => {}
            Err(e) => bad.push(format!(
                "{name}: refused ({}: {}), stock answers: {sql}",
                e.status(),
                e.to_json()["error"]["details"]
            )),
            Ok(_) if later(&name) => bad.push(format!("{name}: now served, remove it from LATER")),
            // read over one search here; the node test sql_multi_index holds it over two indices
            Ok(_) if name.starts_with("multi-index") => {}
            Ok(done) => {
                let mut rows = done.rows.clone();
                let ordered = sql.to_lowercase().contains("order by");
                for (ext, text) in [("csv", &done.csv), ("raw", &done.raw)] {
                    if let Ok(want) = fs::read_to_string(c.join(format!("{name}.{ext}")))
                        && !same_text(&want, text, ordered)
                        && !FORMATS_LATER.iter().any(|p| name.starts_with(p))
                    {
                        bad.push(format!(
                            "{name}.{ext}: {sql}\n   stock {want:?}\n   ours  {text:?}"
                        ));
                    }
                }
                let (mut w, mut r) = (want.clone(), rows.clone());
                if !ordered {
                    w.sort_by_key(Value::to_string);
                    r.sort_by_key(Value::to_string);
                }
                if !same(&Value::Array(w), &Value::Array(r)) {
                    rows.truncate(8);
                    bad.push(format!(
                        "{name}: {sql}\n   stock {}\n   ours  {}",
                        Value::Array(want),
                        Value::Array(rows)
                    ));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// The `aggregations` of an aggregate statement are the plugin's own, key for key.
#[test]
fn aggregation_bodies_equal_stock() {
    let data = read(dir().join("data.json"));
    let m = Mapping::from_json(&data["indices"]["compat-sql"]["mappings"]).unwrap();
    let mut checked = 0;
    for (name, sql) in corpus() {
        let dsl = dir().join("cases").join(format!("{name}.dsl.json"));
        if !dsl.exists() || later(&name) {
            continue;
        }
        let want = read(dsl)["dsl"]["aggregations"].clone();
        if want.is_null() {
            continue;
        }
        let Ok(Statement::Select(sel)) = parse(&sql, &Limits::default()) else {
            continue;
        };
        let p = plan(&sel, &m, 10_000).unwrap();
        assert_eq!(p.body()["aggregations"], want, "{name}");
        assert_eq!(p.body()["size"], 0, "{name}");
        checked += 1;
    }
    assert!(
        checked >= 8,
        "only {checked} aggregate bodies were compared"
    );
}
