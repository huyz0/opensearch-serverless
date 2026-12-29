//! Tests of a stock member's copy statistics: what the commit it holds
//! counts, with no request.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats, Flag, StoreStats};

use super::super::super::shard_actions::refuse::shard_not_available;
use super::super::engine::Engine;
use super::tests::{copy, hybrid, member, searched, write};
use oss_meta::CommitSegments;

fn docs(stats: &CommonStats) -> Option<i64> {
    stats.docs.as_ref().map(|d| d.count)
}

fn only(flag: Flag) -> CommonStatsFlags {
    CommonStatsFlags {
        bits: 1 << (flag as u32),
        ..CommonStatsFlags::default()
    }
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
    // Nothing published yet: no count is made up, and every other asked
    // section is still there, at zero.
    let unpublished = one.writers.stats(&shard, &all).unwrap();
    assert_eq!(docs(&unpublished), None);
    let zeros = CommonStats {
        docs: None,
        store: Some(StoreStats {
            size_in_bytes: 0,
            reserved_size: -1,
        }),
        ..CommonStats::for_flags(&all)
    };
    assert_eq!(unpublished, zeros);
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(write(&one.writers, "b").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    let requests = store.meter().total();
    let primary = one.writers.stats(&shard, &all).unwrap();
    let newest = one
        .writers
        .role
        .newest_commit(&shard.index.uuid, 0)
        .unwrap();
    // The segments' files, as the Java sums them: not `segments_N`.
    let commit = CommitSegments::of_manifest(&newest).unwrap();
    let segments: u64 = commit.segments.iter().map(|s| s.bytes.unwrap()).sum();
    assert!(commit.bytes.unwrap() > segments);
    assert!(segments > 0);
    let counted = DocsStats {
        count: 2,
        deleted: 0,
        total_size_in_bytes: i64::try_from(segments).unwrap(),
    };
    assert_eq!(primary.docs, Some(counted));
    let kept = StoreStats {
        size_in_bytes: 0,
        reserved_size: -1,
    };
    assert_eq!(primary.store, Some(kept));
    // Every asked section it cannot count is zeros, not absent: the Java
    // coordinator adds each answer into its own with no null check.
    let expected = CommonStats {
        docs: Some(counted),
        store: Some(kept),
        ..CommonStats::for_flags(&all)
    };
    assert_eq!(primary, expected);
    assert!(primary.request_cache.is_some() && primary.recovery.is_some());
    // Only the sections asked.
    let asked = one.writers.stats(&shard, &only(Flag::Store)).unwrap();
    assert!(asked.docs.is_none() && asked.store.is_some());
    let asked = one.writers.stats(&shard, &only(Flag::Docs)).unwrap();
    assert!(asked.docs.is_some() && asked.store.is_none());
    let asked = one
        .writers
        .stats(&shard, &only(Flag::RequestCache))
        .unwrap();
    let cache = CommonStats::for_flags(&only(Flag::RequestCache));
    assert_eq!(asked, cache);
    // A replica counts the commit it last read, once it has read one.
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), None);
    assert_eq!(store.meter().total(), requests, "statistics ask nothing");
    assert_eq!(searched(&two.writers, &shard).0, 2);
    let requests = store.meter().total();
    assert_eq!(two.writers.stats(&shard, &all).unwrap().docs, Some(counted));
    assert_eq!(store.meter().total(), requests, "statistics ask nothing");
    // Another incarnation is not held; a copy closed here forgets its count.
    let mut other = shard.clone();
    other.index.uuid = "another-uuid".into();
    let refused = one.writers.stats(&other, &all).unwrap_err();
    assert!(shard_not_available(&refused), "{refused:?}");
    two.writers.close(&shard);
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), None);
}

#[test]
fn a_promoted_copy_never_counts_what_it_read_as_a_replica() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    let shard = copy(&state, true).shard;
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let all = CommonStatsFlags::all();
    assert!(write(&one.writers, "a").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    assert_eq!(searched(&two.writers, &shard).0, 1);
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), Some(1));
    assert!(write(&one.writers, "b").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    one.writers.close(&shard);
    two.writers.promote(&state, &copy(&state, true)).unwrap();
    // Held now, it counts only what it publishes: nothing until then (a
    // gap of the spec), never the older commit it read as a replica.
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), None);
    assert!(write(&two.writers, "c").failure.is_none());
    two.writers.refresh(&shard).unwrap();
    assert_eq!(docs(&two.writers.stats(&shard, &all).unwrap()), Some(3));
}
