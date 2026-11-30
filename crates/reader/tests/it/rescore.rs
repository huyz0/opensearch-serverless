//! A query rescore over a plain index: which hits its window reaches, how the modes combine
//! the two scores, and what is refused.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

/// Documents `i` with tag `t<i % 16>`, numbered `n = i`, in four segments.
fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("rescore", 100).segments_of(25).with_texts(1);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(store, cache, "", &spec.name, 0).expect("opens")
}

/// A first pass that gives every document the score 3, and a rescore of `inner` over `window`.
fn run(shard: &OpenShard<Emulator>, window: u32, inner: &str) -> Result<Hits, ShardError> {
    let body = format!(
        r#"{{"size":100,"query":{{"constant_score":{{"filter":{{"match_all":{{}}}},"boost":3}}}},"rescore":{{"window_size":{window},"query":{{{inner}}}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

/// Documents tagged `t2` (2, 18, 34, ...) score 5 in the rescore query.
const TAGGED: &str =
    r#""rescore_query":{"constant_score":{"filter":{"term":{"tag":"t2"}},"boost":5}}"#;

fn scores(hits: &Hits) -> Vec<(i32, f32)> {
    hits.hits
        .iter()
        .map(|h| (h.doc, h.score.expect("a score")))
        .collect()
}

fn refusal(r: Result<Hits, ShardError>) -> String {
    format!("{:?}", r.expect_err("refused").failure)
}

fn parse_reason(rest: &str) -> String {
    let body = format!(r#"{{"rescore":{{{rest}}}}}"#);
    match parse_chunks([body.as_bytes()]) {
        Err(e) => e.into_failure().reason,
        Ok(s) => panic!("parsed {s:?}"),
    }
}

#[test]
fn only_the_hits_inside_the_window_are_rescored() {
    let shard = shard();
    // the first pass ties every document; the window takes the first three of them
    let got = run(&shard, 3, TAGGED).expect("searches");
    let s = scores(&got);
    assert_eq!(s.len(), 100);
    assert_eq!(s[0], (2, 8.0), "{s:?}");
    assert_eq!(got.max_score, Some(8.0));
    assert!(
        s[1..].iter().all(|(_, score)| *score == 3.0),
        "documents 18 and 34 are outside the window: {s:?}"
    );
    // a window of one holds document 0, which the query does not match
    let got = run(&shard, 1, TAGGED).expect("searches");
    assert!(scores(&got).iter().all(|(_, s)| *s == 3.0));
    // a wider one reaches every tagged document
    let got = run(&shard, 100, TAGGED).expect("searches");
    let boosted = scores(&got).iter().filter(|(_, s)| *s == 8.0).count();
    assert_eq!(boosted, 7, "documents 2, 18, 34, 50, 66, 82 and 98");
}

#[test]
fn the_score_modes_combine_the_first_pass_and_the_rescore() {
    let shard = shard();
    // document 2: the first pass scores 3 with its weight 2, the rescore 5 with its weight 1
    for (mode, want) in [
        ("total", 11.0),
        ("max", 6.0),
        ("min", 5.0),
        ("avg", 5.5),
        ("multiply", 30.0),
        ("MAX", 6.0),
    ] {
        let inner =
            format!(r#"{TAGGED},"query_weight":2,"rescore_query_weight":1,"score_mode":"{mode}""#);
        let got = run(&shard, 100, &inner).expect("searches");
        let doc2 = scores(&got)
            .into_iter()
            .find(|(d, _)| *d == 2)
            .expect("doc 2");
        assert_eq!(doc2.1, want, "{mode}");
    }
}

#[test]
fn a_rescore_query_reads_the_points_and_the_norms_it_needs() {
    let shard = shard();
    // a number range needs the points, a match the norms of its field
    let range = r#""rescore_query":{"constant_score":{"filter":{"range":{"n":{"gte":7,"lte":7}}},"boost":5}}"#;
    let got = run(&shard, 100, range).expect("searches");
    assert_eq!(scores(&got)[0], (7, 8.0));
    let text = r#""rescore_query":{"match":{"x0":"w3"}}"#;
    let got = run(&shard, 100, text).expect("searches");
    assert!(scores(&got)[0].1 > 3.0, "{:?}", scores(&got));
}

#[test]
fn a_window_over_the_result_window_is_refused() {
    let shard = shard();
    let ok = run(&shard, 10000, TAGGED);
    assert!(ok.is_ok(), "{:?}", ok.err());
    let said = refusal(run(&shard, 10001, TAGGED));
    assert!(
        said.contains("Rescore window [10001] is too large"),
        "{said}"
    );
}

#[test]
fn a_rescore_with_a_sort_is_refused() {
    let shard = shard();
    let body = format!(
        r#"{{"sort":[{{"n":"asc"}}],"rescore":{{"window_size":10,"query":{{{TAGGED}}}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let said = refusal(search(&shard, "idx", &source, &Analyzer::standard(None)));
    assert!(said.contains("Cannot use [sort] option"), "{said}");
}

#[test]
fn a_rescore_body_names_what_it_does_not_read() {
    let a = parse_reason(r#""query":{"query_weight":{}}"#);
    assert!(a.contains("unknown field [query_weight]"), "{a}");
    let b = parse_reason(r#""query":{"query_weight":[1]}"#);
    assert!(b.contains("unknown field [query_weight]"), "{b}");
    let c = parse_reason(r#""query":{"score_mode":"sideways","rescore_query":{"match_all":{}}}"#);
    assert!(c.contains("illegal score_mode [sideways]"), "{c}");
}
