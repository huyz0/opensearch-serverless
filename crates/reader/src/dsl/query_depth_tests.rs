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
}

const TERM: &str = r#"{"term":{"x0":"w3"}}"#;
const SPAN: &str = r#"{"span_term":{"x0":"w3"}}"#;

fn kinds() -> Vec<(&'static str, Kind)> {
    vec![
        (
            "bool",
            Kind {
                wrap: |q| format!(r#"{{"bool":{{"must":[{q}]}}}}"#),
                per_level: 3,
                leaf: TERM,
            },
        ),
        (
            "constant_score",
            Kind {
                wrap: |q| format!(r#"{{"constant_score":{{"filter":{q}}}}}"#),
                per_level: 2,
                leaf: TERM,
            },
        ),
        (
            "dis_max",
            Kind {
                wrap: |q| format!(r#"{{"dis_max":{{"queries":[{q}]}}}}"#),
                per_level: 3,
                leaf: TERM,
            },
        ),
        (
            "function_score",
            Kind {
                wrap: |q| format!(r#"{{"function_score":{{"query":{q}}}}}"#),
                per_level: 2,
                leaf: TERM,
            },
        ),
        (
            "span_first",
            Kind {
                wrap: |q| format!(r#"{{"span_first":{{"match":{q},"end":5}}}}"#),
                per_level: 2,
                leaf: SPAN,
            },
        ),
        (
            "span_or",
            Kind {
                wrap: |q| format!(r#"{{"span_or":{{"clauses":[{q}]}}}}"#),
                per_level: 3,
                leaf: SPAN,
            },
        ),
    ]
}

/// A search body whose innermost query starts `extra` containers past the
/// limit (0: exactly at it), with a highlight and, where served, an
/// explanation.
fn body(kind: &Kind, extra: usize) -> String {
    // The body's root and the query object are 2 deep.
    let levels = (MAX_QUERY_DEPTH - 2) / kind.per_level;
    assert_eq!(
        2 + levels * kind.per_level,
        MAX_QUERY_DEPTH,
        "a whole level"
    );
    let mut q = kind.leaf.to_owned();
    for _ in 0..levels + extra {
        q = (kind.wrap)(&q);
    }
    // This node does not explain a span query yet.
    let explain = kind.leaf == TERM;
    format!(r#"{{"query":{q},"highlight":{{"fields":{{"x0":{{}}}}}},"explain":{explain}}}"#)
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
        assert!(out.contains("<em>w3</em>"), "{name}: {out}");
        let e = run(body(&kind, 1)).expect_err(name);
        assert!(
            e.contains(&format!("past this node's limit of [{MAX_QUERY_DEPTH}]")),
            "{name}: {e}"
        );
    }
}
