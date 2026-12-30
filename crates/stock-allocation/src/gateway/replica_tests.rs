use oss_stock_wire::gateway::{
    MetadataSnapshot, RetentionLease, StoreFileMetadata, StoreFilesEntry, StoreFilesMetadata,
};
use oss_stock_wire::shard::{Index, ShardId};

use super::{Matching, Primary, Store, operation_based, same_file};

fn file(name: &str, length: i64, checksum: &str) -> StoreFileMetadata {
    StoreFileMetadata {
        name: name.into(),
        length,
        checksum: checksum.into(),
        written_by: "10.3.0".into(),
        hash: checksum.as_bytes().to_vec(),
    }
}

fn entry(
    files: Vec<StoreFileMetadata>,
    leases: &[(&str, i64)],
    sync: Option<&str>,
) -> StoreFilesEntry {
    StoreFilesEntry {
        store: StoreFilesMetadata {
            shard: ShardId {
                index: Index {
                    name: "i".into(),
                    uuid: "u".into(),
                },
                id: 0,
            },
            snapshot: MetadataSnapshot {
                files,
                commit_user_data: sync
                    .map(|s| vec![("sync_id".to_owned(), s.to_owned())])
                    .unwrap_or_default(),
                num_docs: 0,
            },
            leases: leases
                .iter()
                .map(|(node, seq)| RetentionLease {
                    id: format!("peer_recovery/{node}"),
                    retaining_sequence_number: *seq,
                    timestamp: 1,
                    source: "peer recovery".into(),
                })
                .collect(),
        },
        exception: None,
    }
}

#[test]
fn an_answer_with_no_files_reads_as_the_caches_empty_store() {
    // Leases on an empty answer are dropped, as Java's placeholder has none.
    let empty = entry(Vec::new(), &[("n1", 5)], Some("s"));
    let store = Store::of(&empty);
    assert!(store.is_empty());
    assert_eq!(store.retaining("n1"), -1);
    assert_eq!(store.sync_id(), None);
    let full = entry(vec![file("a", 1, "x")], &[("n1", 5)], Some("s"));
    let store = Store::of(&full);
    assert_eq!((store.retaining("n1"), store.retaining("n2")), (5, -1));
    assert_eq!(store.sync_id(), Some("s"));
}

#[test]
fn a_file_is_the_same_only_by_length_checksum_and_hash() {
    let a = file("a", 10, "x");
    assert!(same_file(&a, &file("b", 10, "x")));
    assert!(!same_file(&a, &file("a", 11, "x")));
    assert!(!same_file(&a, &file("a", 10, "y")));
    let mut other_hash = file("a", 10, "x");
    other_hash.hash = b"z".to_vec();
    assert!(!same_file(&a, &other_hash));
}

#[test]
fn a_no_op_match_outranks_retained_operations_and_bytes() {
    let primary = entry(
        vec![file("a", 100, "x"), file("b", 50, "y")],
        &[("p", 10), ("n2", 10), ("n3", 4)],
        Some("s1"),
    );
    let store = Store::of(&primary);
    let primary = Primary::new("p", &store);
    let ahead = entry(vec![file("a", 100, "z")], &[], None);
    let behind = entry(vec![file("a", 100, "x"), file("b", 50, "y")], &[], None);
    let synced = entry(vec![file("a", 100, "z")], &[], Some("s1"));
    let noop = Matching::of(&primary, "n2", &Store::of(&ahead));
    let retained = Matching::of(&primary, "n3", &Store::of(&behind));
    let by_sync = Matching::of(&primary, "n4", &Store::of(&synced));
    assert!(noop.noop && noop.bytes == 0 && noop.any());
    assert!(!retained.noop && retained.retaining == 4 && retained.bytes == 150);
    assert!(by_sync.noop && by_sync.retaining == -1);
    assert_eq!(noop.cmp(&retained), std::cmp::Ordering::Greater);
    assert_eq!(noop.cmp(&by_sync), std::cmp::Ordering::Greater);
    let nothing = Matching::of(&primary, "n5", &Store::of(&ahead));
    assert!(!nothing.any());
}

#[test]
fn an_operation_based_recovery_needs_a_store_and_a_sync_id_or_lease() {
    let primary = entry(vec![file("a", 1, "x")], &[("n2", 3)], Some("s1"));
    let primary = Store::of(&primary);
    let leased = entry(vec![file("a", 1, "x")], &[], None);
    let synced = entry(vec![file("a", 1, "x")], &[], Some("s1"));
    let neither = entry(vec![file("a", 1, "x")], &[], Some("s2"));
    let empty = entry(Vec::new(), &[], Some("s1"));
    let stores = vec![
        ("n2", Store::of(&leased)),
        ("n3", Store::of(&synced)),
        ("n4", Store::of(&neither)),
        ("n5", Store::of(&empty)),
    ];
    assert!(operation_based(&primary, &stores, "n2"));
    assert!(operation_based(&primary, &stores, "n3"));
    assert!(!operation_based(&primary, &stores, "n4"));
    assert!(!operation_based(&primary, &stores, "n5"));
    assert!(!operation_based(&primary, &stores, "n6"));
}

#[test]
fn a_replica_with_no_active_primary_is_refused_by_kind() {
    use std::sync::Arc;

    use oss_stock_cluster_state::wire::settings::SettingValue;

    use crate::allocation::RoutingAllocation;
    use crate::copy::Copy;
    use crate::delay::DelayClock;
    use crate::error::AllocationError;
    use crate::nodes::RoutingNodes;
    use crate::testkit::{decided, shard};

    let refusal = |search_copy: bool, search_index: bool| {
        let mut state = decided("no_settings");
        if search_index {
            let mut index = state.metadata.indices.get("i").unwrap().as_ref().clone();
            index.settings.0.insert(
                super::SEARCH_ONLY.to_owned(),
                SettingValue::String("true".into()),
            );
            state.metadata.indices.insert("i".into(), Arc::new(index));
        }
        let table = state.routing_table.indices.get("i").unwrap();
        let mut routing = table.shards.get(&0).unwrap().shards[0].clone();
        routing.search_only = search_copy;
        let copy = Copy {
            shard: shard(&state, "i", 0),
            routing,
            unassigned_nanos: 0,
        };
        let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
        let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
        super::no_primary(&copy, &round).unwrap_err()
    };
    // Only a search replica of a search-only index is the unported case.
    assert!(matches!(
        refusal(true, true),
        AllocationError::Unsupported { .. }
    ));
    for (search_copy, search_index) in [(true, false), (false, true), (false, false)] {
        let err = refusal(search_copy, search_index);
        assert!(
            matches!(err, AllocationError::Inconsistent { .. }),
            "{search_copy} {search_index}: {err}"
        );
    }
}
