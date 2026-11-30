//! A sort by a field under a nested object, and the sorts refused beside `search_after`:
//! which child gives a parent its value, the filter that picks children, and what is refused.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: i32 = 12;
/// A block is a document's two children, then the document.
const BLOCK: i32 = 3;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("sortn", DOCS as usize)
        .segments_of(4)
        .with_nested();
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

fn run(shard: &OpenShard<Emulator>, body: &str) -> Result<Hits, String> {
    let source = parse_chunks([body.as_bytes()]).map_err(|e| e.into_failure().reason)?;
    search(shard, "idx", &source, &Analyzer::standard(None)).map_err(|e| format!("{:?}", e.failure))
}

/// The parent of document `i` is the last of its block.
fn parent(i: i32) -> i32 {
    i * BLOCK + 2
}

fn order(h: &Hits) -> Vec<i32> {
    h.hits.iter().map(|h| h.doc).collect()
}

fn sorted(sort: &str) -> Result<Hits, String> {
    run(
        &shard(),
        &format!(r#"{{"size":20,"query":{{"match_all":{{}}}},"sort":[{sort}]}}"#),
    )
}

#[test]
fn a_parent_sorts_by_its_lowest_child_ascending_and_its_highest_descending() {
    // the children of document i hold c.k = 10 i and 10 i + 1
    let asc = sorted(r#"{"c.k":{"order":"asc","nested":{"path":"c"}}}"#).expect("asc");
    assert_eq!(order(&asc), (0..DOCS).map(parent).collect::<Vec<_>>());
    let desc = sorted(r#"{"c.k":{"order":"desc","nested":{"path":"c"}}}"#).expect("desc");
    assert_eq!(
        order(&desc),
        (0..DOCS).rev().map(parent).collect::<Vec<_>>()
    );
    // a keyword field sorts by its word
    let words = sorted(r#"{"c.w":{"order":"desc","nested":{"path":"c"}}}"#).expect("words");
    let mut want: Vec<i32> = (0..DOCS).collect();
    want.sort_by_key(|i| std::cmp::Reverse(format!("w{i}-1")));
    assert_eq!(
        order(&words),
        want.into_iter().map(parent).collect::<Vec<_>>()
    );
}

#[test]
fn a_filter_picks_the_children_that_count_and_the_others_sort_last() {
    let got = sorted(
        r#"{"c.k":{"order":"asc","nested":{"path":"c","filter":{"terms":{"c.w":["w5-0","w3-1"]}}}}}"#,
    )
    .expect("filtered");
    let got = order(&got);
    // document 3 counts as 31, document 5 as 50; the rest have no counted child
    assert_eq!(got[..2], [parent(3), parent(5)], "{got:?}");
    assert_eq!(got.len(), DOCS as usize);
}

#[test]
fn a_nested_sort_is_refused_on_the_fields_it_cannot_serve_and_without_its_path() {
    for field in ["_doc", "_seq_no"] {
        let said =
            sorted(&format!(r#"{{"{field}":{{"nested":{{"path":"c"}}}}}}"#)).expect_err("refused");
        assert!(said.contains(&format!("sorting on [{field}]")), "{said}");
    }
    let said = sorted(r#"{"c.k":{"nested":{"path":"nope"}}}"#).expect_err("refused");
    assert!(
        said.contains("failed to find nested object under path [nope]"),
        "{said}"
    );
}

#[test]
fn search_after_refuses_a_nested_sort_and_a_script_sort() {
    let shard = shard();
    let nested = r#""sort":[{"c.k":{"nested":{"path":"c"}}}],"search_after":[1]"#;
    let said = run(&shard, &format!(r#"{{{nested}}}"#)).expect_err("refused");
    assert!(said.contains("[search_after] with a nested sort"), "{said}");
    let script =
        r#"{"_script":{"type":"number","script":{"lang":"expression","source":"doc['n'].value"}}}"#;
    // the script sort alone is served, and with `search_after` it is refused
    let ok = run(&shard, &format!(r#"{{"sort":[{script}]}}"#));
    assert!(ok.is_ok(), "{:?}", ok.err());
    let said = run(
        &shard,
        &format!(r#"{{"sort":[{script}],"search_after":[1]}}"#),
    )
    .expect_err("refused");
    assert!(
        said.contains("a [_script] sort with [search_after]"),
        "{said}"
    );
    // a plain field sort with `search_after` is served
    let ok = run(&shard, r#"{"sort":[{"n":"asc"}],"search_after":[3]}"#);
    assert!(ok.is_ok(), "{:?}", ok.err());
}

/// Sorts by the nested `c.k` with `filter` picking the children, and returns the first two
/// parents (as document numbers) of the order.
fn firsts(filter: &str) -> Vec<i32> {
    let got = sorted(&format!(
        r#"{{"c.k":{{"order":"asc","nested":{{"path":"c","filter":{filter}}}}}}}"#
    ))
    .expect("filtered");
    order(&got)[..2].iter().map(|d| (d - 2) / BLOCK).collect()
}

#[test]
fn a_boolean_filter_keeps_every_one_of_its_lists() {
    // a keyword term carries a constant-score wrapper the filter must shed in every list
    let w3 = r#"{"term":{"c.w":"w3-1"}}"#;
    let w5 = r#"{"term":{"c.w":"w5-0"}}"#;
    // only document 3's child counts (c.k 31); the rest have none and follow in order
    assert_eq!(firsts(&format!(r#"{{"bool":{{"must":[{w3}]}}}}"#)), [3, 0]);
    assert_eq!(
        firsts(&format!(r#"{{"bool":{{"filter":[{w3}]}}}}"#)),
        [3, 0]
    );
    assert_eq!(
        firsts(&format!(
            r#"{{"bool":{{"should":[{w5}],"minimum_should_match":1}}}}"#
        )),
        [5, 0]
    );
    assert_eq!(
        firsts(&format!(
            r#"{{"bool":{{"should":[{w3},{w5}],"minimum_should_match":1,"must_not":[{w3}]}}}}"#
        )),
        [5, 0]
    );
    assert_eq!(
        firsts(&format!(r#"{{"constant_score":{{"filter":{w3}}}}}"#)),
        [3, 0]
    );
}

#[test]
fn a_script_sort_orders_by_the_script_ascending_or_descending() {
    let shard = shard();
    let script = |order: &str| {
        format!(
            r#"{{"size":3,"sort":[{{"_script":{{"type":"number","order":"{order}","script":{{"lang":"expression","source":"doc['n'].value"}}}}}}]}}"#
        )
    };
    let asc = run(&shard, &script("asc")).expect("asc");
    let desc = run(&shard, &script("desc")).expect("desc");
    // the parents are the documents of `n`; a script reads `n` of each
    assert_eq!(order(&asc), [parent(0), parent(1), parent(2)]);
    assert_eq!(order(&desc), [parent(11), parent(10), parent(9)]);
}
