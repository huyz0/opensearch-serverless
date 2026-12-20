//! Tests for the page cache and thread pool sections of node stats.

use super::{thread_pool, write_page_cache};
use crate::nodes_route::GateCounts;
use lucene_store::page_cache::{PageCache, PageCacheConfig};

// docs/specs/page-cache-file-limits AC-4
#[test]
fn the_page_caches_counters_are_reported_as_numbers_beside_whether_demand_paging_works() {
    let cache = PageCache::new(PageCacheConfig::default()).expect("cache");
    let mut out = b"{\"x\":0".to_vec();
    write_page_cache(&mut out, &cache).expect("written");
    out.push(b'}');
    let v: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
    let section = &v["page_cache"];
    for key in [
        "heap_open_bytes",
        "heap_opens",
        "demand_paged_opens",
        "spill_open_bytes",
        "spill_opens",
        "disk_footprint_bytes",
        "disk_hits",
        "disk_kept_pages",
        "disk_rejected_pages",
        "store_requests",
        "store_fetched_bytes",
    ] {
        assert_eq!(section[key], 0, "{key} of a cache nothing has read");
    }
    assert_eq!(
        section["demand_paging_available"],
        lucene_store::page_cache::demand_paging_available()
    );
}

// docs/specs/node-stats AC-7
#[test]
fn the_search_pool_is_the_search_gates_counters_and_the_others_stay_zeros() {
    let draw = |gate| {
        let mut out = b"{\"x\":0".to_vec();
        thread_pool(&mut out, gate).expect("written");
        out.push(b'}');
        serde_json::from_slice::<serde_json::Value>(&out).expect("JSON")["thread_pool"].clone()
    };
    let gate = GateCounts {
        slots: 8,
        in_use: 3,
        waiting: 2,
        admitted: 41,
        overflow: 6,
    };
    let pools = draw(Some(gate));
    let search = &pools["search"];
    assert_eq!(search["threads"], 8);
    assert_eq!(search["largest"], 8);
    assert_eq!(search["active"], 3);
    assert_eq!(search["queue"], 2);
    assert_eq!(search["completed"], 41);
    assert_eq!(search["rejected"], 6, "searches that ran past a full gate");
    assert_eq!(pools["write"]["completed"], 0);
    assert_eq!(pools["get"]["threads"], 0);
    assert_eq!(draw(None)["search"]["threads"], 0, "no gate installed");
}
