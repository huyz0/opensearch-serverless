//! docs/specs/wildcard-field AC-2: every pattern query over a `wildcard` field
//! agrees with a brute-force match of the same lines, after bulks that make many
//! segments, deletes and updates, with the node's own merging, at several block
//! shifts.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::arithmetic_side_effects)] // ARITH: ids and offsets in a test

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

const DOCS: usize = 1200;
const BATCH: usize = 50;

fn config(root: &std::path::Path) -> NodeConfig {
    let root = root.display().to_string();
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "50",
                _ => return None,
            }
            .to_owned(),
        )
    };
    NodeConfig::from_lookup(lookup).expect("valid")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

/// A deterministic line for document `i`: a method, an area, two numbers and a status.
fn line(i: usize) -> String {
    let methods = ["GET", "POST", "PUT", "DELETE", "get"];
    let areas = ["api", "static", "admin", "checkout", "Admin", "caf\u{e9}"];
    let h = i.wrapping_mul(2_654_435_761) >> 3;
    format!(
        "{} /{}/{}/{} {}",
        methods[h % 5],
        areas[(h / 5) % 6],
        h % 5000,
        (h / 7) % 900,
        [200, 301, 404, 500][(h / 11) % 4]
    )
}

/// `*` and `?` glob match over characters.
fn glob(p: &[char], s: &[char]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some(('*', rest)) => (0..=s.len()).any(|k| glob(rest, &s[k..])),
        Some(('?', rest)) => !s.is_empty() && glob(rest, &s[1..]),
        Some((c, rest)) => s.first() == Some(c) && glob(rest, &s[1..]),
    }
}

fn matches(kind: &str, pattern: &str, ci: bool, value: &str) -> bool {
    let (p, v) = if ci {
        (pattern.to_lowercase(), value.to_lowercase())
    } else {
        (pattern.to_owned(), value.to_owned())
    };
    let (pc, vc): (Vec<char>, Vec<char>) = (p.chars().collect(), v.chars().collect());
    match kind {
        "term" => p == v,
        "prefix" => glob(&[pc.as_slice(), &['*']].concat(), &vc),
        "wildcard" => glob(&pc, &vc),
        // The regexps used are `.*<literal>.*`.
        "regexp" => v.contains(p.trim_start_matches(".*").trim_end_matches(".*")),
        other => panic!("{other}"),
    }
}

fn search_count(node: &Node, index: &str, kind: &str, pattern: &str, ci: bool) -> usize {
    let query = if ci {
        serde_json::json!({kind: {"line": {"value": pattern, "case_insensitive": true}}})
    } else {
        serde_json::json!({kind: {"line": pattern}})
    };
    let body = serde_json::json!({"query": query, "size": 0, "track_total_hits": true}).to_string();
    let r = call(node, "POST", &format!("/{index}/_search"), Some(&body));
    assert_eq!(r.status, 200, "{kind} {pattern}: {}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    usize::try_from(v["hits"]["total"]["value"].as_u64().expect("total")).expect("fits")
}

const CASES: &[(&str, &str, bool)] = &[
    ("wildcard", "*", false),
    ("wildcard", "*/api/*", false),
    ("wildcard", "*ADMIN*", false),
    ("wildcard", "*ADMIN*", true),
    ("wildcard", "GET*", false),
    ("wildcard", "get*", true),
    ("wildcard", "*200", false),
    ("wildcard", "??? /*", false),
    ("wildcard", "*/4?/*", false),
    ("wildcard", "*caf\u{e9}*", false),
    ("wildcard", "*UPDATED*", false),
    ("wildcard", "*/x/y", false),
    ("wildcard", "zzz*zzz", false),
    ("prefix", "POST /", false),
    ("prefix", "UPDATED 1", false),
    ("regexp", ".*checkout.*", false),
    ("regexp", ".*404.*", false),
    ("regexp", ".*UPDATED.*", false),
    ("term", "UPDATED 14 /x/y", false),
];

fn check(node: &Node, index: &str, model: &BTreeMap<usize, Vec<String>>, phase: &str) {
    for (kind, pattern, ci) in CASES {
        let want = model
            .values()
            .filter(|vs| vs.iter().any(|v| matches(kind, pattern, *ci, v)))
            .count();
        let got = search_count(node, index, kind, pattern, *ci);
        assert_eq!(got, want, "{phase}: {kind} {pattern:?} ci={ci}");
    }
}

fn bulk(node: &Node, index: &str, ops: &[String]) {
    let r = call(
        node,
        "POST",
        &format!("/{index}/_bulk?refresh=true"),
        Some(&(ops.join("\n") + "\n")),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains(r#""errors":false"#), "{}", r.text());
}

/// A document: a second value for every fifth id, as an array.
fn values(i: usize) -> Vec<String> {
    if i.is_multiple_of(5) {
        vec![line(i), line(i + 1)]
    } else {
        vec![line(i)]
    }
}

fn index_op(i: usize, values: &[String]) -> [String; 2] {
    let line = if values.len() == 1 {
        serde_json::json!(values[0])
    } else {
        serde_json::json!(values)
    };
    [
        format!("{{\"index\":{{\"_id\":\"{i}\"}}}}"),
        serde_json::json!({"line": line, "n": i}).to_string(),
    ]
}

fn run(node: &Node, index: &str, shift: u32) {
    let body = format!(
        r#"{{"settings":{{"index.number_of_shards":1,"index.serverless.wildcard.block_shift":{shift}}},"mappings":{{"properties":{{"line":{{"type":"wildcard"}},"n":{{"type":"integer"}}}}}}}}"#
    );
    let started = Instant::now();
    while call(node, "PUT", &format!("/{index}"), Some(&body)).status != 200 {
        assert!(started.elapsed() < Duration::from_secs(20), "type accepted");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut model = BTreeMap::new();
    for start in (0..DOCS).step_by(BATCH) {
        let ops: Vec<String> = (start..start + BATCH)
            .flat_map(|i| index_op(i, &values(i)))
            .collect();
        bulk(node, index, &ops);
        for i in start..start + BATCH {
            model.insert(i, values(i));
        }
    }
    check(node, index, &model, "after the bulks");
    // Deletes against older segments, in several bulks.
    for chunk in (0..DOCS)
        .filter(|i| i % 7 == 0)
        .collect::<Vec<_>>()
        .chunks(40)
    {
        let ops: Vec<String> = chunk
            .iter()
            .map(|i| format!("{{\"delete\":{{\"_id\":\"{i}\"}}}}"))
            .collect();
        bulk(node, index, &ops);
        for i in chunk {
            model.remove(i);
        }
    }
    check(node, index, &model, "after the deletes");
    // Updates replace a value in a newer segment.
    for chunk in (0..DOCS)
        .filter(|i| i % 11 == 3)
        .collect::<Vec<_>>()
        .chunks(40)
    {
        let ops: Vec<String> = chunk
            .iter()
            .flat_map(|i| index_op(*i, &[format!("UPDATED {i} /x/y")]))
            .collect();
        bulk(node, index, &ops);
        for i in chunk {
            model.insert(*i, vec![format!("UPDATED {i} /x/y")]);
        }
    }
    check(node, index, &model, "after the updates");
    // Churn so the merge policy folds the segments; the answers must not move.
    for round in 0..12 {
        let ops: Vec<String> = (0..4)
            .flat_map(|k| index_op(DOCS + round * 4 + k, &values(DOCS + round * 4 + k)))
            .collect();
        bulk(node, index, &ops);
        for k in 0..4 {
            model.insert(DOCS + round * 4 + k, values(DOCS + round * 4 + k));
        }
    }
    check(node, index, &model, "after the merges");
}

// docs/specs/wildcard-field AC-2
#[test]
fn pattern_queries_agree_with_a_brute_force_match_over_deletes_updates_and_merges_at_several_block_shifts()
 {
    let dir = TempDir::new("wildcard-brute");
    let node = start(&config(dir.path())).expect("starts");
    let r = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wildcard.enabled":true}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    for (shift, index) in [(0, "shift0"), (2, "shift2"), (5, "shift5"), (10, "shift10")] {
        run(&node, index, shift);
    }
}
