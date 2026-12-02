//! Searches with the span queries on a shard; compiled only under
//! `#[cfg(test)]`.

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
    let spec = Spec::new("spans", DOCS).segments_of(15).with_texts(2);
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

/// The matching documents, each scored above zero, in doc order.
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

fn st(field: &str, value: &str) -> String {
    format!(r#"{{"span_term":{{"{field}":"{value}"}}}}"#)
}

fn near(a: &str, b: &str, slop: u32, in_order: bool) -> String {
    format!(r#"{{"span_near":{{"clauses":[{a},{b}],"slop":{slop},"in_order":{in_order}}}}}"#)
}

#[test]
fn span_queries_find_the_documents_whose_words_are_so_arranged() {
    let shard = shard();
    // Document 3 holds `w3 u8` in `x0` and `w4 u9` in `x1`.
    assert_eq!(doc_words(3, 0), ["w3", "u8"]);
    assert_eq!(doc_words(3, 1), ["w4", "u9"]);
    let q = |body: &str| docs(&hits(&shard, body));
    let (w3, u8) = (st("x0", "w3"), st("x0", "u8"));
    let u8_docs = want(|_, b| b == "u8");
    assert!(u8_docs.len() > 1 && u8_docs.contains(&3));
    assert_eq!(q(&u8), u8_docs);
    assert_eq!(q(&near(&w3, &u8, 0, true)), [3]);
    assert!(q(&near(&u8, &w3, 0, true)).is_empty());
    assert_eq!(q(&near(&u8, &w3, 0, false)), [3]);
    assert_eq!(
        q(&format!(
            r#"{{"span_or":{{"clauses":[{w3},{}]}}}}"#,
            st("x0", "w4")
        )),
        want(|a, _| a == "w3" || a == "w4")
    );
    // `u8` is the second word: it ends at 2.
    assert!(q(&format!(r#"{{"span_first":{{"match":{u8},"end":1}}}}"#)).is_empty());
    assert_eq!(
        q(&format!(r#"{{"span_first":{{"match":{u8},"end":2}}}}"#)),
        u8_docs
    );
    // `u8` one position after `w3` is excluded only with `pre` 1.
    let not = |pre: u32| format!(r#"{{"span_not":{{"include":{u8},"exclude":{w3},"pre":{pre}}}}}"#);
    assert_eq!(q(&not(0)), u8_docs);
    let others: Vec<usize> = u8_docs.iter().copied().filter(|&d| d != 3).collect();
    assert_eq!(q(&not(1)), others);
    // `w3` one position before `u8` is excluded only with `post` 1.
    let post = |n: u32| format!(r#"{{"span_not":{{"include":{w3},"exclude":{u8},"post":{n}}}}}"#);
    assert_eq!(q(&post(0)), [3]);
    assert!(q(&post(1)).is_empty());
    let phrase = near(&w3, &u8, 0, true);
    assert_eq!(
        q(&format!(
            r#"{{"span_containing":{{"big":{phrase},"little":{u8}}}}}"#
        )),
        [3]
    );
    assert_eq!(
        q(&format!(
            r#"{{"span_within":{{"big":{phrase},"little":{u8}}}}}"#
        )),
        [3]
    );
    // `x1`'s `u9` masked as `x0` follows `x0`'s `w3` in document 3 only.
    let masked = |word: &str| {
        let inner = st("x1", word);
        format!(r#"{{"field_masking_span":{{"query":{inner},"field":"x0"}}}}"#)
    };
    assert_eq!(q(&near(&w3, &masked("u9"), 0, true)), [3]);
    assert!(q(&near(&w3, &masked("u8"), 0, true)).is_empty());
}

/// A single span term scores as the term query does.
#[test]
fn a_span_term_scores_as_a_term_query() {
    let shard = shard();
    let span = hits(&shard, &st("x0", "u8"));
    let term = hits(&shard, r#"{"term":{"x0":"u8"}}"#);
    let scores = |h: &Hits| {
        let mut out: Vec<(i32, u32)> = h
            .hits
            .iter()
            .map(|h| (h.doc, h.score.expect("scored").to_bits()))
            .collect();
        out.sort_unstable();
        out
    };
    assert!(!term.hits.is_empty());
    assert_eq!(scores(&span), scores(&term));
}
