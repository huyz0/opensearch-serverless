//! The query depth limit, held against a 2 MiB thread stack; compiled only
//! under `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::MAX_QUERY_DEPTH;
use crate::dsl::parse_chunks;
use crate::response::write_response;
use crate::search::search;
use crate::{OpenShard, open_shard};

/// The stack of this node's threads: Rust's default for a spawned thread
/// and a tokio worker.
const STACK: usize = 2 << 20;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("deep", 40).segments_of(15).with_texts(1);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", &spec.name, 0).expect("opens")
}

/// A compound query, the containers each level adds and its leaf.
struct Kind {
    wrap: fn(&str) -> String,
    per_level: usize,
    leaf: &'static str,
    /// The query around the nested part, and how deep the nested part's
    /// root then starts.
    outer: fn(&str) -> String,
    base: usize,
}

fn itself(q: &str) -> String {
    q.to_owned()
}

fn intervals(rule: &str) -> String {
    format!(r#"{{"intervals":{{"x0":{rule}}}}}"#)
}

const TERM: &str = r#"{"term":{"x0":"w3"}}"#;
const SPAN: &str = r#"{"span_term":{"x0":"w3"}}"#;
const RULE: &str = r#"{"match":{"query":"w3"}}"#;

fn kinds() -> Vec<(&'static str, Kind)> {
    vec![
        (
            "bool",
            Kind {
                wrap: |q| format!(r#"{{"bool":{{"must":[{q}]}}}}"#),
                per_level: 3,
                leaf: TERM,
                outer: itself,
                base: 2,
            },
        ),
        (
            "constant_score",
            Kind {
                wrap: |q| format!(r#"{{"constant_score":{{"filter":{q}}}}}"#),
                per_level: 2,
                leaf: TERM,
                outer: itself,
                base: 2,
            },
        ),
        (
            "dis_max",
            Kind {
                wrap: |q| format!(r#"{{"dis_max":{{"queries":[{q}]}}}}"#),
                per_level: 3,
                leaf: TERM,
                outer: itself,
                base: 2,
            },
        ),
        (
            "function_score",
            Kind {
                wrap: |q| format!(r#"{{"function_score":{{"query":{q}}}}}"#),
                per_level: 2,
                leaf: TERM,
                outer: itself,
                base: 2,
            },
        ),
        (
            "span_first",
            Kind {
                wrap: |q| format!(r#"{{"span_first":{{"match":{q},"end":5}}}}"#),
                per_level: 2,
                leaf: SPAN,
                outer: itself,
                base: 2,
            },
        ),
        (
            "span_or",
            Kind {
                wrap: |q| format!(r#"{{"span_or":{{"clauses":[{q}]}}}}"#),
                per_level: 3,
                leaf: SPAN,
                outer: itself,
                base: 2,
            },
        ),
        (
            "bool, one clause as an object",
            Kind {
                wrap: |q| format!(r#"{{"bool":{{"filter":{q}}}}}"#),
                per_level: 2,
                leaf: TERM,
                outer: itself,
                base: 2,
            },
        ),
        (
            "intervals all_of",
            Kind {
                wrap: |r| format!(r#"{{"all_of":{{"intervals":{r}}}}}"#),
                per_level: 2,
                leaf: RULE,
                outer: intervals,
                base: 4,
            },
        ),
        (
            "intervals any_of",
            Kind {
                wrap: |r| format!(r#"{{"any_of":{{"intervals":[{r}]}}}}"#),
                per_level: 3,
                leaf: RULE,
                outer: intervals,
                base: 4,
            },
        ),
    ]
}

/// A search body nested `extra` levels past the deepest one allowed (0: at
/// it), with a highlight and, where served, an
/// explanation.
fn body(kind: &Kind, extra: usize) -> String {
    let levels = (MAX_QUERY_DEPTH - kind.base) / kind.per_level;
    // The deepest whole level that starts within the limit.
    assert!(kind.base + (levels + 1) * kind.per_level > MAX_QUERY_DEPTH);
    let mut q = kind.leaf.to_owned();
    for _ in 0..levels + extra {
        q = (kind.wrap)(&q);
    }
    let q = (kind.outer)(&q);
    // This node does not explain a span or intervals query yet.
    let explain = kind.leaf == TERM;
    // Nor highlight an intervals query.
    let highlight = if kind.leaf == RULE {
        ""
    } else {
        r#","highlight":{"fields":{"x0":{}}}"#
    };
    format!(r#"{{"query":{q}{highlight},"explain":{explain}}}"#)
}

/// Parses, searches and writes `body` on a thread with this node's stack.
fn run(body: String) -> Result<String, String> {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let shard = shard();
            let source =
                parse_chunks([body.as_bytes()]).map_err(|e| format!("{:?}", e.into_failure()))?;
            let hits = search(&shard, "idx", &source, &Analyzer::standard(None))
                .map_err(|e| format!("{e:?}"))?;
            let mut out = Vec::new();
            write_response(&mut out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(()))
                .map_err(|e| format!("{e:?}"))?;
            Ok(String::from_utf8(out).expect("utf-8"))
        })
        .expect("spawns")
        .join()
        .expect("no panic")
}

/// The deepest query allowed of each compound kind is answered, highlighted
/// and explained on a 2 MiB stack; one level more is refused.
#[test]
fn the_deepest_query_allowed_runs_on_a_two_mebibyte_stack() {
    for (name, kind) in kinds() {
        let out = run(body(&kind, 0)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(out.contains(r#""_id":"#), "{name}: {out}");
        assert!(
            kind.leaf == RULE || out.contains("<em>w3</em>"),
            "{name}: {out}"
        );
        let e = run(body(&kind, 1)).expect_err(name);
        assert!(
            e.contains(r#"kind: "illegal_argument_exception", reason: "the query is nested"#)
                && e.contains(&format!("past this node's limit of [{MAX_QUERY_DEPTH}]")),
            "{name}: {e}"
        );
    }
}

/// Aggregations nested `levels` deep, each a `global` holding the next.
fn nested_aggs(levels: usize) -> String {
    let mut aggs = r#"{"m":{"max":{"field":"n"}}}"#.to_owned();
    for _ in 0..levels {
        aggs = format!(r#"{{"g":{{"global":{{}},"aggs":{aggs}}}}}"#);
    }
    format!(r#"{{"size":0,"aggs":{aggs}}}"#)
}

/// Nested aggregations are refused past four levels once parsed; the parse
/// itself is held to the depth limit, so a deep chain is refused on a
/// 2 MiB stack rather than overflowing it.
#[test]
fn deep_aggregations_are_refused_without_overflowing_the_stack() {
    // The top `aggs` object is 2 deep and each level adds 2: 63 levels
    // put the innermost at exactly the limit.
    let e = run(nested_aggs(63)).expect_err("too deep to aggregate");
    assert!(e.contains("aggregations nested more than 3 levels"), "{e}");
    let e = run(nested_aggs(64)).expect_err("past the depth limit");
    assert!(e.contains(r#"kind: "illegal_argument_exception""#), "{e}");
    assert!(
        e.contains(&format!(
            "the aggregations object is nested [{}] objects and arrays deep, past this node's \
             limit of [{MAX_QUERY_DEPTH}]",
            MAX_QUERY_DEPTH + 2
        )),
        "{e}"
    );
    // Far past it, still refused.
    let e = run(nested_aggs(400)).expect_err("past the depth limit");
    assert!(e.contains("the aggregations object is nested"), "{e}");
}
