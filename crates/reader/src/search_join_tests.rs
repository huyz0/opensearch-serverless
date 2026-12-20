//! What a search reserves for its `has_child` and `has_parent` joins;
//! compiled only under `#[cfg(test)]`.

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::reserved;
use crate::dsl::parse_chunks;
use crate::search::hits_bytes;
use crate::{OpenShard, open_shard};

/// A shard of 18 Lucene documents (six blocks of three).
fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("jb", 6).segments_of(4).with_nested();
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
    open_shard(Arc::new(store), cache, "", "jb", 0).expect("opens")
}

/// The collected bits of 18 ordinals.
const BITS: usize = 3;

fn of(shard: &OpenShard<Emulator>, body: &str) -> usize {
    reserved(&parse_chunks([body.as_bytes()]).expect("parses"), shard)
}

fn child(extra: &str) -> String {
    format!(r#"{{"has_child":{{"type":"a","query":{{"match_all":{{}}}}{extra}}}}}"#)
}

// docs/specs/join-queries AC-5
#[test]
fn each_join_reserves_its_ordinals_by_score_mode() {
    let shard = shard();
    let q = |q: &str| of(&shard, &format!(r#"{{"query":{q}}}"#));
    assert_eq!(of(&shard, r#"{"size":3}"#), 0);
    assert_eq!(q(r#"{"match_all":{}}"#), 0);
    assert_eq!(q(&child("")), BITS);
    assert_eq!(q(&child(r#","score_mode":"max""#)), BITS + 18 * 8);
    assert_eq!(q(&child(r#","score_mode":"avg""#)), BITS + 18 * 12);
    assert_eq!(q(&child(r#","min_children":2"#)), BITS + 18 * 4);
    assert_eq!(q(&child(r#","max_children":3"#)), BITS + 18 * 4);
    assert_eq!(
        q(r#"{"has_parent":{"parent_type":"p","query":{"match_all":{}},"score":true}}"#),
        BITS + 18 * 8
    );
    // A join inside another join's query, a bool, a constant score, a
    // dis_max, a function score and a nested query each count.
    let inner = child("");
    let nested = format!(
        r#"{{"bool":{{"must":[{inner}],"filter":[{{"constant_score":{{"filter":{inner}}}}}],"should":[{{"dis_max":{{"queries":[{inner}]}}}},{{"function_score":{{"query":{inner}}}}},{{"nested":{{"path":"c","query":{inner}}}}}]}}}}"#
    );
    assert_eq!(q(&nested), 5 * BITS);
    let outer = format!(r#"{{"has_parent":{{"parent_type":"p","query":{inner}}}}}"#);
    assert_eq!(q(&outer), 2 * BITS);
}

// docs/specs/join-queries AC-5
#[test]
fn a_named_join_is_counted_again_and_the_search_reserves_it() {
    let shard = shard();
    let named = child(r#","score_mode":"max","_name":"n""#);
    assert_eq!(
        of(&shard, &format!(r#"{{"query":{named}}}"#)),
        2 * (BITS + 18 * 8)
    );
    // A named join in the post filter is resolved only while it is scored.
    let body = format!(r#"{{"post_filter":{named}}}"#);
    assert_eq!(of(&shard, &body), BITS + 18 * 8);
    let plain = parse_chunks([br#"{"size":3}"#.as_slice()]).expect("parses");
    let joined = format!(
        r#"{{"size":3,"query":{}}}"#,
        child(r#","score_mode":"max""#)
    );
    let joined = parse_chunks([joined.as_bytes()]).expect("parses");
    assert_eq!(
        hits_bytes(&joined, &shard) - hits_bytes(&plain, &shard),
        BITS + 18 * 8
    );
}

#[test]
fn scoped_joins_budget_map_and_dictionary_scratch() {
    let source=parse_chunks([br#"{"query":{"scoped_has_child":{"type":"answer","scope_prefix":"q","query":{"match_all":{}}}}}"#.as_slice()]).unwrap();
    let q = source.query.unwrap();
    assert_eq!(super::query_bytes(&q, 18, &|_| 4096), BITS + 18 * 64 + 4096);
    assert_eq!(super::query_bytes(&q, usize::MAX, &|_| 4096), usize::MAX);
}
