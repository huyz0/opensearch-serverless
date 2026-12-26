//! Tests of a stock member's copy statistics: what the commit it holds
//! counts, with no request.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, Flag, StoreStats};

use super::super::super::shard_actions::refuse::shard_not_available;
use super::super::engine::Engine;
use super::tests::{copy, hybrid, member, searched, write};

fn docs(stats: &CommonStats) -> Option<i64> {
    stats.docs.as_ref().map(|d| d.count)
}

#[test]
fn a_copy_counts_its_commits_documents_and_keeps_no_store() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    let shard = copy(&state, true).shard;
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let all = CommonStatsFlags::all();
    // Nothing published yet: no count is made up.
    assert_eq!(docs(&one.writers.stats(&shard, &all).unwrap()), None);
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(write(&one.writers, "b").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    let requests = store.meter().total();
    let primary = one.writers.stats(&shard, &all).unwrap();
    assert_eq!(docs(&primary), Some(2));
    assert!(primary.docs.as_ref().unwrap().total_size_in_bytes > 0);
    let kept = StoreStats {
        size_in_bytes: 0,
        reserved_size: -1,
    };
    assert_eq!(primary.store, Some(kept));
    // Every section it cannot count is absent, not zero.
    let expected = CommonStats {
        docs: primary.docs,
        store: Some(kept),
        ..CommonStats::default()
    };
    assert_eq!(primary, expected);
    // Only the sections asked.
    let store_only = CommonStatsFlags {
        bits: 1 << (Flag::Store as u32),
        ..CommonStatsFlags::default()
    };
    let asked = one.writers.stats(&shard, &store_only).unwrap();
    assert!(asked.docs.is_none() && asked.store.is_some());
    // A replica counts the commit it last read, once it has read one.
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), None);
    assert_eq!(store.meter().total(), requests, "statistics ask nothing");
    assert_eq!(searched(&two.writers, &shard).0, 2);
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), Some(2));
    // Another incarnation, or a copy closed here, is not held.
    let mut other = shard.clone();
    other.index.uuid = "another-uuid".into();
    let refused = one.writers.stats(&other, &all).unwrap_err();
    assert!(shard_not_available(&refused), "{refused:?}");
    two.writers.close(&shard);
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), None);
}
