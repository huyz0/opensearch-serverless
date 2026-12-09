//! docs/specs/search-term-suggest: the `term` suggester on one shard.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::*;
use crate::dsl::parse_chunks;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

fn shard(name: &str) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    // Four segments of 50 documents; `x0` holds `w<i % 50> u<7i % 13>`.
    for (key, bytes) in blobs("", &Spec::new(name, 200).segments_of(50).with_texts(1)) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", name, 0).expect("opens")
}

fn run_body(shard: &OpenShard<Emulator>, body: &str) -> Result<Hits, ShardError> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn option(text: &str, score: f32, freq: i32) -> TermOption {
    TermOption {
        text: text.to_owned(),
        score,
        freq,
    }
}

// AC-2
#[test]
fn a_term_gets_the_shards_terms_within_its_edits_best_first() {
    let shard = shard("suggest-run");
    let hits = run_body(
        &shard,
        r#"{"suggest":{"s":{"text":"W1x","term":{"field":"x0","min_word_length":1}}}}"#,
    )
    .expect("searches");
    let [s] = hits.suggest.as_slice() else {
        panic!("one suggestion: {:?}", hits.suggest);
    };
    assert_eq!((s.name.as_str(), s.size, s.sort), ("s", 5, SortBy::Score));
    let [entry] = s.entries.as_slice() else {
        panic!("one term: {:?}", s.entries);
    };
    // Analysed as the field is: lower-cased, at the text's offsets.
    assert_eq!(
        (entry.text.as_str(), entry.offset, entry.length),
        ("w1x", 0, 3)
    );
    // One edit: `w10` to `w19` (1 - 1/3) and `w1` (1 - 1/2), each in 4
    // documents; two edits score under the accuracy. The shard keeps its
    // `shard_size` of 5, by score, then frequency, then term.
    let third = 1.0 - 1.0 / 3.0;
    let expected: Vec<TermOption> = ["w10", "w11", "w12", "w13", "w14"]
        .iter()
        .map(|t| option(t, third, 4))
        .collect();
    assert_eq!(entry.options, expected);
    // A suggestion alone collects no hits and reports a total of 0.
    assert_eq!((hits.total, hits.exact, hits.tracked), (0, true, true));
    assert!(hits.hits.is_empty() && hits.max_score.is_none());
}

// AC-2
#[test]
fn a_larger_shard_size_and_the_modes_change_what_a_shard_keeps() {
    let shard = shard("suggest-modes");
    let entry = |term: &str| {
        let body = format!(
            r#"{{"query":{{"match_all":{{}}}},"size":1,"suggest":{{"s":{{"text":"w1x","term":{{"field":"x0","min_word_length":1,{term}}}}}}}}}"#
        );
        let hits = run_body(&shard, &body).expect("searches");
        // With a query, the hits are the query's.
        assert_eq!((hits.total, hits.hits.len()), (200, 1));
        hits.suggest[0].entries[0].options.clone()
    };
    let all = entry(r#""shard_size":20"#);
    assert_eq!(all.len(), 11, "{all:?}");
    assert_eq!(all[10], option("w1", 0.5, 4));
    // A term the shard holds gets nothing by default, and others with `always`.
    let held = |mode: &str| {
        let body = format!(
            r#"{{"suggest":{{"s":{{"text":"w12","term":{{"field":"x0","min_word_length":1{mode}}}}}}}}}"#
        );
        run_body(&shard, &body).expect("searches").suggest[0].entries[0]
            .options
            .len()
    };
    assert_eq!(held(""), 0);
    // A term in more than `max_term_freq` of the documents (1% by default;
    // `w12` is in 2%) gets nothing even with `always`, and others with a
    // higher limit.
    assert_eq!(held(r#","suggest_mode":"always""#), 0);
    assert!(held(r#","suggest_mode":"always","max_term_freq":10"#) > 0);
    // `popular` keeps only terms more frequent than the text's: none here.
    assert_eq!(held(r#","suggest_mode":"popular","max_term_freq":10"#), 0);
    // A term shorter than `min_word_length` gets nothing.
    let short = run_body(
        &shard,
        r#"{"suggest":{"s":{"text":"w1x","term":{"field":"x0"}}}}"#,
    )
    .expect("searches");
    assert!(short.suggest[0].entries[0].options.is_empty());
}

// AC-2
#[test]
fn a_keyword_field_suggests_for_the_whole_text() {
    let shard = shard("suggest-keyword");
    let hits = run_body(
        &shard,
        r#"{"suggest":{"s":{"text":"t1x","term":{"field":"tag","min_word_length":1,"size":2}}}}"#,
    )
    .expect("searches");
    let entry = &hits.suggest[0].entries[0];
    assert_eq!(
        (entry.text.as_str(), entry.offset, entry.length),
        ("t1x", 0, 3)
    );
    assert_eq!(entry.options[0].text, "t10");
}

// AC-3
#[test]
fn an_unmapped_field_and_what_is_not_served_are_refused() {
    let shard = shard("suggest-refused");
    let reason = |body: &str| match run_body(&shard, body) {
        Err(e) => e.failure.reason.clone(),
        Ok(h) => panic!("answered {:?}", h.suggest),
    };
    assert_eq!(
        reason(r#"{"suggest":{"s":{"text":"a","term":{"field":"nope"}}}}"#),
        "no mapping found for field [nope]"
    );
    assert!(
        reason(r#"{"suggest":{"s":{"text":"a","term":{"field":"x0","analyzer":"french"}}}}"#)
            .contains("not supported by this node yet")
    );
    assert!(
        reason(
            r#"{"suggest":{"s":{"text":"a","term":{"field":"x0","shard_size":3000,"max_inspections":4}}}}"#
        )
        .contains("over the [10000] this node serves")
    );
}

// AC-5
#[test]
fn the_reservation_covers_each_term_option_and_the_walk() {
    let specs = |opts: &str| {
        let body =
            format!(r#"{{"suggest":{{"s":{{"text":"ab cd","term":{{"field":"x0",{opts}}}}}}}}}"#);
        parse_chunks([body.as_bytes()])
            .expect("parses")
            .suggest
            .expect("given")
            .terms
    };
    let bytes = reserved(&specs(r#""shard_size":7"#));
    // Five characters: at most five terms, each with seven options.
    assert!(bytes >= 5 * 7 * OPTION_BYTES, "{bytes}");
    // Each candidate a walk may queue is reserved, twice (queue and seen
    // set), at least the bytes of a term of the text.
    let few = reserved(&specs(r#""shard_size":7,"max_inspections":1"#));
    let many = reserved(&specs(r#""shard_size":7,"max_inspections":101"#));
    assert!(many - few >= 2 * 7 * 100 * "ab cd".len(), "{few} {many}");
    // The walk is bounded by what the node serves, not by the request.
    let capped = reserved(&specs(r#""shard_size":100000,"max_inspections":1"#));
    let over = reserved(&specs(r#""shard_size":100000,"max_inspections":1000"#));
    assert_eq!(capped, over);
    assert_eq!(reserved(&[]), 0);
}

// AC-5
#[test]
fn a_request_walks_at_most_its_terms_limit() {
    let shard = shard("suggest-cap");
    let words = |n: usize| vec!["w1x"; n].join(" ");
    let body = |a: usize, b: usize| {
        format!(
            r#"{{"suggest":{{"a":{{"text":"{}","term":{{"field":"x0"}}}},"b":{{"text":"{}","term":{{"field":"x0"}}}}}}}}"#,
            words(a),
            words(b)
        )
    };
    let at = run_body(&shard, &body(MAX_TOKENS - 1, 1)).expect("at the limit");
    assert_eq!(
        at.suggest[0].entries.len() + at.suggest[1].entries.len(),
        MAX_TOKENS
    );
    // One term over, summed across the suggestions, is refused.
    for (a, b) in [(MAX_TOKENS, 1), (MAX_TOKENS + 1, 1), (1, MAX_TOKENS)] {
        match run_body(&shard, &body(a, b)) {
            Err(e) => assert!(
                e.failure
                    .reason
                    .contains("more than [100] terms to suggest for in one request"),
                "{}",
                e.failure.reason
            ),
            Ok(_) => panic!("{a}+{b} terms answered"),
        }
    }
}

// AC-2
#[test]
fn a_suggestion_alone_runs_nothing_that_orders_or_narrows_hits() {
    let shard = shard("suggest-only");
    // A sort on a text field fails if run.
    let hits = run_body(
        &shard,
        r#"{"sort":[{"x0":"asc"}],"min_score":9,"track_total_hits":false,
        "suggest":{"s":{"text":"w1x","term":{"field":"x0","min_word_length":1}}}}"#,
    )
    .expect("searches");
    assert_eq!((hits.total, hits.tracked), (0, false));
    assert!(hits.hits.is_empty());
    assert_eq!(hits.suggest[0].entries[0].options.len(), 5);
    // An empty suggest section is still a suggestion alone.
    let empty = run_body(&shard, r#"{"suggest":{}}"#).expect("searches");
    assert!(empty.hits.is_empty() && empty.suggest.is_empty());
    assert_eq!(empty.total, 0);
}
