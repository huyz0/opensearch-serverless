//! Searches with the `intervals` query on a shard; compiled only under
//! `#[cfg(test)]`.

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
    let spec = Spec::new("intervals", DOCS).segments_of(15).with_texts(1);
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
    let body = format!(r#"{{"size":100,"query":{{"intervals":{{"x0":{query}}}}}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

fn docs(h: &Hits) -> Vec<usize> {
    let mut out: Vec<usize> = h
        .hits
        .iter()
        .map(|h| {
            assert!(h.score.expect("scored") > 0.0);
            usize::try_from(h.doc).expect("doc")
        })
        .collect();
    out.sort_unstable();
    out
}

/// The documents whose two words of `x0` satisfy `keep(first, second)`.
fn want(keep: impl Fn(&str, &str) -> bool) -> Vec<usize> {
    (0..DOCS)
        .filter(|&i| {
            let [a, b] = doc_words(i, 0);
            keep(&a, &b)
        })
        .collect()
}

#[test]
fn rules_find_the_documents_whose_words_are_so_arranged() {
    let shard = shard();
    // Document 3 holds `w3 u8`; `u8` is also in other documents.
    let [w, u] = doc_words(3, 0);
    assert_eq!((w.as_str(), u.as_str()), ("w3", "u8"));
    let phrase = want(|a, b| a == "w3" && b == "u8");
    assert_eq!(phrase, [3]);
    let q = |body: &str| docs(&hits(&shard, body));
    assert_eq!(
        q(r#"{"match":{"query":"w3 u8","mode":"ordered","max_gaps":0}}"#),
        phrase
    );
    assert!(q(r#"{"match":{"query":"u8 w3","mode":"ordered"}}"#).is_empty());
    assert_eq!(q(r#"{"match":{"query":"u8 w3"}}"#), phrase);
    assert_eq!(
        q(r#"{"match":{"query":"u8 w3","mode":"unordered_no_overlap"}}"#),
        phrase
    );
    let u8_docs = want(|_, b| b == "u8");
    assert!(u8_docs.len() > 1);
    assert_eq!(q(r#"{"match":{"query":"u8"}}"#), u8_docs);
    // `any_of` is the union, `all_of` the combination.
    assert_eq!(
        q(r#"{"any_of":{"intervals":[{"match":{"query":"w3"}},{"match":{"query":"w4"}}]}}"#),
        want(|a, _| a == "w3" || a == "w4")
    );
    assert_eq!(
        q(
            r#"{"all_of":{"intervals":[{"match":{"query":"w3"}},{"match":{"query":"u8"}}],
            "mode":"ordered","max_gaps":0}}"#
        ),
        phrase
    );
    // Filters: `w3` before `u8` is document 3; `u8` before `w3` is none.
    assert_eq!(
        q(r#"{"match":{"query":"w3","filter":{"before":{"match":{"query":"u8"}}}}}"#),
        phrase
    );
    assert!(
        q(r#"{"match":{"query":"u8","filter":{"before":{"match":{"query":"w3"}}}}}"#).is_empty()
    );
    assert_eq!(
        q(r#"{"match":{"query":"u8","filter":{"after":{"match":{"query":"w3"}}}}}"#),
        phrase
    );
    // Every `w3 u8` interval holds `u8`, so `not_containing` leaves none.
    assert_eq!(
        q(r#"{"match":{"query":"w3 u8","filter":{"containing":{"match":{"query":"u8"}}}}}"#),
        phrase
    );
    assert!(
        q(r#"{"match":{"query":"w3 u8","filter":{"not_containing":{"match":{"query":"u8"}}}}}"#)
            .is_empty()
    );
    // A word in no document matches nothing.
    assert!(q(r#"{"match":{"query":"absent"}}"#).is_empty());
}

/// The engine's highlighter does not read an interval query's terms, so a
/// highlight is refused rather than answered empty.
#[test]
fn highlighting_an_intervals_query_is_refused() {
    let shard = shard();
    let body = r#"{"query":{"intervals":{"x0":{"match":{"query":"w3"}}}},
        "highlight":{"fields":{"x0":{}}}}"#;
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let e = search(&shard, "idx", &source, &Analyzer::standard(None)).expect_err("refused");
    let text = format!("{e:?}");
    assert!(
        text.contains("highlighting an [intervals] query is not supported by this node yet"),
        "{text}"
    );
}
