//! docs/specs/ppl-grok AC-2 and AC-3.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    let m = Mapping::from_json(&json!({"properties": {"name": {"type": "keyword"}}})).unwrap();
    plan(&parse_ppl(ppl, &Limits::default())?, &m, 200)
}

fn datarows(ppl: &str, doc: &Value) -> Value {
    let p = planned(ppl).unwrap();
    let hits = json!({"hits": {"total": {"value": 1}, "hits": [{"_source": doc}]}});
    let r = rows(&p, &hits).unwrap();
    let out: Value = serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap();
    out["datarows"].clone()
}

// AC-2
#[test]
fn pieces_add_columns_in_order_and_an_unaliased_one_adds_none() {
    let q = "source=t | grok name '%{WORD:w}-%{INT}-%{NUMBER:n} %{GREEDYDATA:rest}' | fields w, n, rest";
    assert_eq!(
        datarows(q, &json!({"name": "ab-12-3.5 tail end"})),
        json!([["ab", "3.5", "tail end"]])
    );
}

// AC-2
#[test]
fn a_miss_gives_empty_strings() {
    let q = "source=t | grok name '%{INT:i}' | fields i";
    assert_eq!(datarows(q, &json!({"name": "abc"})), json!([[""]]));
}

// AC-2
#[test]
fn every_builtin_matches_its_shape() {
    for (piece, text, want) in [
        ("NOTSPACE", "ab cd", "ab"),
        ("USERNAME", "a.b_c d", "a.b_c"),
        ("IPV4", "x 10.0.0.1 y", "10.0.0.1"),
        ("DATA", "ab", ""),
        ("SPACE", "ab", ""),
        ("USER", "u-1", "u-1"),
    ] {
        let q = format!("source=t | grok name '%{{{piece}:g}}' | fields g");
        assert_eq!(
            datarows(&q, &json!({"name": text})),
            json!([[want]]),
            "{piece}"
        );
    }
}

// AC-3
#[test]
fn an_unknown_name_and_an_unclosed_piece_are_a_400() {
    for q in [
        "source=t | grok name '%{NOPE:x}' | fields x",
        "source=t | grok name '%{WORD:x' | fields x",
        "source=t | grok name '%{WORD}' | fields name",
    ] {
        assert!(planned(q).is_err(), "{q}");
    }
}
