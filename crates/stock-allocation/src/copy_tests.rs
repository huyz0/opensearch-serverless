use super::*;
use crate::unassigned::{plain, reason};

fn index() -> Index {
    Index {
        name: "i".into(),
        uuid: "u".into(),
    }
}

fn started(primary: bool, search_only: bool) -> Copy {
    Copy {
        shard: ShardId::new(&index(), 0),
        routing: ShardRouting {
            current_node_id: Some("n1".into()),
            relocating_node_id: None,
            primary,
            search_only,
            state: state::STARTED,
            recovery_source: None,
            unassigned_info: None,
            allocation_id: Some(allocation("a".into(), None)),
            expected_shard_size: None,
        },
        unassigned_nanos: 0,
    }
}

#[test]
fn a_relocation_makes_its_target_and_unwinds() {
    let source = started(true, false).relocate("n2", 50, "t".into());
    assert!(source.relocating() && source.active() && source.assigned());
    assert_eq!(source.relocation_id(), Some("t"));
    assert_eq!(source.routing.expected_shard_size, Some(50));
    let target = source.relocation_target().unwrap();
    assert!(target.is_relocation_target() && target.initializing() && target.primary());
    assert_eq!(
        (target.node(), target.relocating_node()),
        (Some("n2"), Some("n1"))
    );
    assert_eq!(
        (target.allocation_id(), target.relocation_id()),
        (Some("t"), Some("a"))
    );
    assert_eq!(target.routing.recovery_source, Some(RecoverySource::Peer));
    let back = source.cancel_relocation();
    assert!(back.started() && back.relocation_id().is_none() && back.relocating_node().is_none());
    let done = target.move_to_started();
    assert_eq!(
        (done.allocation_id(), done.relocation_id()),
        (Some("t"), None)
    );
    assert!(done.started() && done.routing.recovery_source.is_none());
    assert!(started(true, false).relocation_target().is_none());
    let searcher = started(false, true).relocate("n2", 1, "s".into());
    assert_eq!(
        searcher
            .relocation_target()
            .unwrap()
            .routing
            .recovery_source,
        Some(RecoverySource::EmptyStore)
    );
}

#[test]
fn unassigning_picks_the_recovery_source_java_picks() {
    let info = plain(reason::NODE_LEFT, "gone".into(), 7, true);
    let existing = RecoverySource::ExistingStore {
        bootstrap_new_history_uuid: false,
    };
    let primary = started(true, false).move_to_unassigned(info.clone(), 9);
    assert_eq!(primary.routing.recovery_source, Some(existing.clone()));
    assert_eq!(primary.unassigned_nanos, 9);
    assert!(primary.unassigned() && !primary.assigned() && primary.allocation_id().is_none());
    let searcher = started(false, true).move_to_unassigned(info.clone(), 9);
    assert_eq!(searcher.routing.recovery_source, Some(existing));
    let replica = started(false, false).move_to_unassigned(info.clone(), 9);
    assert_eq!(replica.routing.recovery_source, Some(RecoverySource::Peer));
    let demoted = primary.move_unassigned_from_primary();
    assert!(!demoted.primary() && demoted.routing.recovery_source == Some(RecoverySource::Peer));
    let again = demoted.update_unassigned(
        plain(reason::NODE_LEFT, "x".into(), 8, false),
        RecoverySource::EmptyStore,
    );
    assert_eq!(again.unassigned_info().map(|i| i.delayed), Some(false));
    assert_eq!(
        again.routing.recovery_source,
        Some(RecoverySource::EmptyStore)
    );
}

#[test]
fn initializing_takes_an_existing_or_a_new_id() {
    let unassigned = started(false, false)
        .move_to_unassigned(plain(reason::INDEX_CREATED, "c".into(), 1, false), 0);
    let fresh = unassigned.initialize("n3", None, "new".into(), 10);
    assert_eq!(
        (fresh.node(), fresh.allocation_id()),
        (Some("n3"), Some("new"))
    );
    assert!(fresh.initializing() && fresh.routing.expected_shard_size == Some(10));
    let kept = unassigned.initialize("n3", Some("old"), "new".into(), 10);
    assert_eq!(kept.allocation_id(), Some("old"));
    let again = kept.reinitialize_replica("re".into());
    assert_eq!(again.allocation_id(), Some("re"));
    assert!(kept.same_allocation(&kept) && !kept.same_allocation(&again));
    assert!(!unassigned.same_allocation(&unassigned));
    let promoted = started(false, false).move_active_replica_to_primary();
    assert!(promoted.primary() && !promoted.search_only());
    let target = started(false, false)
        .relocate("n2", 5, "t".into())
        .relocation_target()
        .unwrap();
    let alone = target.remove_relocation_source();
    assert!(!alone.is_relocation_target() && alone.relocation_id().is_none());
    assert_eq!(ShardId::new(&index(), 3).to_string(), "[i][3]");
}
