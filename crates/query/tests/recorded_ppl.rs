//! The recorded stock PPL corpus (`fixtures/sql`, stock 3.10.0): every statement gives
//! stock's rows and schema over the same documents, or is refused with stock's error, or
//! is listed in `LATER` and still refused.

// ARITH: the evaluator runs over six small documents; the fixtures are a few small
// recorded files, read once.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/eval.rs"]
mod eval;

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

/// Statements this slice refuses, each served by a later slice or by the node.
// `ppl-reverse-after-head`: the plugin reverses the rows a head kept, which a reversed sort cannot give.
// `ppl-span-*`: a named span, a time unit and a fractional width are not served; stock's text span is an engine defect and its zero width an ArithmeticException, ours are named 400s.
// `ppl-regex*`: a Java regular expression is not a Lucene one, so it is not pushed.
// `ppl-bin-*`: a bin over text or a date, bins=, and a fractional span are refused; a bin served as stock is a numeric field with a whole-number span.
// `ppl-stats-where-group`: a condition on a group field after stats is not pushed yet.
const LATER: &[&str] = &[
    "ppl-expand",
    "ppl-patterns",
    "ppl-reverse-after-head",
    "ppl-stats-where-group",
    "ppl-stats-where-and",
    "ppl-span-alias",
    "ppl-span-float",
    "ppl-span-text",
    "ppl-span-zero",
    "ppl-regex",
    "ppl-regex-not",
    "ppl-bin-stats",
    "ppl-bin-text",
    "ppl-bin-date",
    "ppl-bin-bins",
    "ppl-bin-dec",
    "ppl-pct-over",
    "ppl-pct-text",
];

/// Statements about index names: the node resolves the names, so they are checked there.
// `ppl-eval-where` lowers to a Painless `script` query that only the reader's compiler runs.
const NODE: &[&str] = &["ppl-multi-source", "ppl-unknown-index", "ppl-eval-where"];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sql")
}

fn read(p: PathBuf) -> Value {
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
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

fn corpus() -> Vec<(String, String)> {
    let text = fs::read_to_string(dir().join("corpus.txt")).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut p = l.splitn(3, '|');
            match (p.next(), p.next(), p.next()) {
                (Some(n), Some("ppl"), Some(s)) => Some((n.to_owned(), s.to_owned())),
                _ => None,
            }
        })
        .collect()
}

/// What a search of `body` answers over `docs`, by the test evaluator.
fn answer_of(body: &Value, docs: &[Value], mapping: &Value, stmt: &str) -> Value {
    let text = |f: &str| mapping["properties"][f.split('.').next().unwrap()]["type"] == "text";
    let mut hits: Vec<Value> = Vec::new();
    for (i, d) in docs.iter().enumerate() {
        let keep = match body.get("query") {
            None => true,
            Some(q) => eval::matches(d, q, &text).unwrap_or_else(|e| panic!("{stmt}: {e}")),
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
        json!({"hits": {"total": {"value": srcs.len()}, "hits": []}, "aggregations": eval::aggregate(&srcs, aggs)})
    } else {
        let from = body.get("from").and_then(Value::as_u64).unwrap_or(0) as usize;
        let size = body.get("size").and_then(Value::as_u64).unwrap_or(10) as usize;
        let page: Vec<Value> = hits.into_iter().skip(from).take(size).collect();
        json!({"hits": {"total": {"value": page.len(), "relation": "eq"}, "hits": page}})
    }
}

/// Our schema and rows for a statement over the recorded documents.
fn run(
    stmt: &str,
    docs: &[Value],
    mapping: &Value,
) -> Result<(Value, Vec<Value>), oss_query::Error> {
    let m = Mapping::from_json(mapping).unwrap();
    if let Some(table) = oss_query::ppl_describe_target(stmt, &Limits::default()) {
        let out = oss_query::ppl_describe("opensearch", &table, &m, 10_000)?;
        let v: Value = serde_json::from_str(&out).unwrap();
        return Ok((
            v["schema"].clone(),
            v["datarows"].as_array().cloned().unwrap_or_default(),
        ));
    }
    // The recorded statements name `compat-sql`; the planner takes the field part only.
    let sel = parse_ppl(stmt, &Limits::default())?;
    if let Some(index) = sel.join_index() {
        let data = read(dir().join("data.json"));
        let other = &data["indices"][index];
        let rm = Mapping::from_json(&other["mappings"]).unwrap();
        let jp = oss_query::plan_join(&sel, &m, &rm, 10_000)?;
        let left = answer_of(jp.left_body(), docs, mapping, stmt);
        let right = answer_of(
            jp.right_body(),
            other["docs"].as_array().unwrap(),
            &other["mappings"],
            stmt,
        );
        let r = jp.rows(&left, &right)?;
        let out = write(Format::Jdbc, jp.plan(), &r, 1 << 20).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        return Ok((
            v["schema"].clone(),
            v["datarows"].as_array().cloned().unwrap_or_default(),
        ));
    }
    let p = plan(&sel, &m, 10_000)?;
    let answer = answer_of(p.body(), docs, mapping, stmt);
    let r = p.finish(rows(&p, &answer).unwrap());
    let out = write(Format::Jdbc, &p, &r, 1 << 20).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    Ok((
        v["schema"].clone(),
        v["datarows"].as_array().cloned().unwrap_or_default(),
    ))
}

#[test]
fn every_ppl_statement_gives_stock_rows_or_a_listed_refusal() {
    let data = read(dir().join("data.json"));
    let docs = data["indices"]["compat-sql"]["docs"]
        .as_array()
        .unwrap()
        .clone();
    let mapping = data["indices"]["compat-sql"]["mappings"].clone();
    let mut bad = Vec::new();
    let mut served = 0;
    for (name, stmt) in corpus() {
        if NODE.contains(&name.as_str()) {
            continue;
        }
        let later = LATER.contains(&name.as_str());
        let got = run(&stmt, &docs, &mapping);
        let c = dir().join("cases");
        let err = c.join(format!("{name}.error.json"));
        if err.exists() {
            let rec = read(err);
            match (&got, later) {
                (Err(e), false) => {
                    let (a, b) = (e.to_json(), &rec["body"]);
                    for k in ["type", "reason", "details"] {
                        // Stock's syntax error lists tokens of its own grammar; ours names the position.
                        let gap = name == "ppl-syntax-error" && k == "details";
                        if a["error"][k] != b["error"][k] && !gap {
                            bad.push(format!(
                                "{name}: error {k}: stock {} ours {}",
                                b["error"][k], a["error"][k]
                            ));
                        }
                    }
                }
                (Err(_), true) => {}
                (Ok(_), _) => bad.push(format!("{name}: stock refuses, ours answers")),
            }
            continue;
        }
        let rec = read(c.join(format!("{name}.jdbc.json")))["response"].clone();
        match (got, later) {
            (Err(_), true) => {}
            (Err(e), false) => bad.push(format!("{name}: refused ({}) {e:?}: {stmt}", e.status())),
            (Ok(_), true) => bad.push(format!("{name}: now served, remove it from LATER")),
            (Ok((schema, rows)), false) => {
                served += 1;
                let want = rec["datarows"].as_array().cloned().unwrap_or_default();
                let ordered = stmt.contains("sort") || stmt.contains("head");
                let (mut w, mut r) = (want.clone(), rows.clone());
                if !ordered {
                    w.sort_by_key(Value::to_string);
                    r.sort_by_key(Value::to_string);
                }
                if !same(&Value::Array(w), &Value::Array(r)) {
                    bad.push(format!(
                        "{name}: {stmt}\n   stock {}\n   ours  {}",
                        Value::Array(want),
                        Value::Array(rows)
                    ));
                }
                if schema != rec["schema"] {
                    bad.push(format!(
                        "{name}: schema stock {} ours {schema}",
                        rec["schema"]
                    ));
                }
            }
        }
    }
    assert!(served >= 12, "only {served} statements were served");
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}
