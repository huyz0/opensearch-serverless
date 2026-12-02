//! Searches with the `combined_fields` query on a shard; compiled only
//! under `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_words};

use crate::dsl::parse_chunks;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("cfields", DOCS).segments_of(15).with_texts(2);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = StdArc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(StdArc::new(store), cache, "", &spec.name, 0).expect("opens")
}

fn hits(shard: &OpenShard<Emulator>, query: &str) -> Hits {
    let body = format!(r#"{{"size":100,"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

fn scored(h: &Hits) -> Vec<(i32, f32)> {
    let mut out: Vec<(i32, f32)> = h
        .hits
        .iter()
        .map(|h| (h.doc, h.score.expect("scored")))
        .collect();
    out.sort_by_key(|(d, _)| *d);
    out
}

#[test]
fn a_search_scores_the_fields_as_one() {
    let shard = shard();
    // Over one field of weight 1 the query is that field's BM25.
    let one = hits(
        &shard,
        r#"{"combined_fields":{"query":"u3 w7","fields":["x0"]}}"#,
    );
    let plain = hits(&shard, r#"{"match":{"x0":"u3 w7"}}"#);
    assert!(!one.hits.is_empty());
    assert_eq!(one.total, plain.total);
    for ((d1, s1), (d2, s2)) in scored(&one).into_iter().zip(scored(&plain)) {
        assert_eq!(d1, d2);
        assert!((s1 - s2).abs() <= 1e-6 * s2, "doc {d1}: {s1} vs {s2}");
    }
    // Over two: every document with `u3` in either field. Each holds two
    // words a field, so every length is equal and a document's score
    // follows its weighted frequency alone.
    let has = |i: usize, x: usize| doc_words(i, x).iter().any(|w| w == "u3");
    let both = hits(
        &shard,
        r#"{"combined_fields":{"query":"u3","fields":["x0^2","x1"]}}"#,
    );
    let want: Vec<i32> = (0..DOCS)
        .filter(|i| has(*i, 0) || has(*i, 1))
        .map(|i| i32::try_from(i).expect("small"))
        .collect();
    let got = scored(&both);
    assert_eq!(got.iter().map(|(d, _)| *d).collect::<Vec<_>>(), want);
    let score_of = |x: usize| {
        let mut s: Vec<f32> = got
            .iter()
            .filter(|(d, _)| has(usize::try_from(*d).expect("doc"), x))
            .map(|(_, s)| *s)
            .collect();
        s.dedup();
        assert_eq!(s.len(), 1, "field x{x}: {s:?}");
        s[0]
    };
    // A match in the field weighed 2 counts twice.
    assert!(score_of(0) > score_of(1), "{got:?}");
    let even = hits(
        &shard,
        r#"{"combined_fields":{"query":"u3","fields":["x0","x1"]}}"#,
    );
    // BM25F by hand: each document's length is 2 + 2, the average length
    // (80 + 80) / 40, the document frequency the larger of the fields' (3
    // and 3), so a match of `u3` once scores idf / (1 + k1). A field whose
    // norms were not read would make the length 3 and the score higher.
    let idf = (1.0 + (40.0 - 3.0 + 0.5) / (3.0 + 0.5f64)).ln();
    let want = idf / (1.0 + 1.2);
    assert!(!even.hits.is_empty());
    for (d, got) in scored(&even) {
        assert!(
            (f64::from(got) - want).abs() < 1e-5,
            "doc {d}: {got} vs {want}"
        );
    }
}

#[test]
fn highlighting_a_combined_fields_query_is_refused() {
    let shard = shard();
    let body = r#"{"query":{"combined_fields":{"query":"u3","fields":["x0","x1"]}},
        "highlight":{"fields":{"x0":{}}}}"#;
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let e = search(&shard, "idx", &source, &Analyzer::standard(None)).expect_err("refused");
    let text = format!("{e:?}");
    assert!(
        text.contains("highlighting a [combined_fields] query is not supported by this node yet"),
        "{text}"
    );
}
