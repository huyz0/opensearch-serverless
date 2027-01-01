use oss_stock_cluster_state::map::{Map, Set};
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, state};
use oss_stock_cluster_state::routing::{Index, IndexRoutingTable, IndexShardRoutingTable};
use oss_stock_cluster_state::{ClusterState, SettingValue, Settings};
use oss_stock_leader::{LeaderEffect, LeaderSettings, Priority, TaskFailure};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_stock_wire::shard::{Index as WireIndex, ShardId};
use oss_transport::stream::TaskId;

use crate::leader_routing::{Calls, applied, failed_tasks, refused, routed, taken};
use crate::leader_sim::{L, Setup, peer, settle};

const UUID: &str = "i-uuid";

fn copy(node: Option<&str>, primary: bool, at: u8, id: Option<&str>) -> ShardRouting {
    ShardRouting {
        current_node_id: node.map(str::to_owned),
        relocating_node_id: None,
        primary,
        search_only: false,
        state: at,
        recovery_source: None,
        unassigned_info: None,
        allocation_id: id.map(|id| AllocationId {
            id: id.to_owned(),
            relocation_id: None,
            split_child_ids: None,
            parent_id: None,
        }),
        expected_shard_size: None,
    }
}

/// Index `i`: shard 0 has a started primary `p` on `rust`, an
/// initializing replica `r` on `d1`, a replica `m` moving from `d0` to
/// `d1` (its target `m2`) and, when `unassigned`, a replica on no node;
/// shard 1 has an initializing primary `q` on `d0`. Both shards are at
/// primary term 2; shard 0's in-sync set holds `p`, `gone` and `old`.
fn indexed(s: &mut ClusterState, unassigned: bool) {
    let mut moving = copy(Some("d0"), false, state::RELOCATING, Some("m"));
    moving.relocating_node_id = Some("d1".to_owned());
    if let Some(id) = moving.allocation_id.as_mut() {
        id.relocation_id = Some("m2".to_owned());
    }
    let mut zero = vec![
        copy(Some("rust"), true, state::STARTED, Some("p")),
        copy(Some("d1"), false, state::INITIALIZING, Some("r")),
        moving,
    ];
    if unassigned {
        zero.push(copy(None, false, state::UNASSIGNED, None));
    }
    let mut shards = Map::new();
    for (id, copies) in [
        (0, zero),
        (
            1,
            vec![copy(Some("d0"), true, state::INITIALIZING, Some("q"))],
        ),
    ] {
        shards.insert(
            id,
            IndexShardRoutingTable {
                shard_id: id,
                shards: copies,
            },
        );
    }
    let index = Index {
        name: "i".into(),
        uuid: UUID.into(),
    };
    s.routing_table.indices.insert(
        "i".into(),
        std::sync::Arc::new(IndexRoutingTable { index, shards }),
    );
    let mut settings = Settings::default();
    settings
        .0
        .insert("index.uuid".into(), SettingValue::String(UUID.into()));
    let mut in_sync = Map::new();
    in_sync.insert(
        0,
        Set::from_vec(vec!["p".to_owned(), "gone".to_owned(), "old".to_owned()]),
    );
    let mut primary_terms = Map::new();
    primary_terms.insert(0, 2);
    primary_terms.insert(1, 2);
    let metadata = IndexMetadata {
        name: "i".into(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 2,
        state: 0,
        settings,
        mappings: Map::new(),
        aliases: Map::new(),
        custom_data: Map::new(),
        in_sync_allocation_ids: in_sync,
        rollover_infos: Map::new(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms,
    };
    s.metadata
        .indices
        .insert("i".into(), std::sync::Arc::new(metadata));
}

fn leader_with(unassigned: bool, fail: &'static [&'static str], limit: usize) -> (L, Calls) {
    routed(
        Setup {
            nodes: vec![peer("d0", false), peer("d1", false)],
            edit: if unassigned {
                |s| indexed(s, true)
            } else {
                |s| indexed(s, false)
            },
            limit,
            ..Setup::default()
        },
        fail,
    )
}

fn shard(id: i32) -> ShardId {
    ShardId {
        index: WireIndex {
            name: "i".into(),
            uuid: UUID.into(),
        },
        id,
    }
}

fn started(shard_id: i32, id: &str, primary_term: i64) -> StartedShardEntry {
    StartedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(shard_id),
        allocation_id: id.into(),
        primary_term,
        message: "after recovery".into(),
    }
}

fn failed(id: &str, primary_term: i64) -> FailedShardEntry {
    FailedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(0),
        allocation_id: id.into(),
        primary_term,
        message: "boom".into(),
        failure: None,
        mark_as_stale: true,
    }
}

/// The shard-failed answers among `effects`, by call.
fn answered(effects: &[LeaderEffect<u32>]) -> Vec<(u32, Result<(), TaskFailure>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::ShardFailedAnswer { call, result } => Some((*call, result.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn started_copies_start_once_in_a_batch_then_a_reroute_follows_publication() {
    let (mut l, calls) = leader_with(true, &[], 16);
    l.shard_started(started(1, "q", 2), 0);
    // These queue behind the first batch's publication, as one batch.
    l.shard_started(started(0, "r", 0), 0);
    l.shard_started(started(0, "r", 0), 0);
    // A replica's request carries the index's term, unchecked.
    l.shard_started(started(0, "m2", 1), 0);
    l.shard_started(started(0, "gone", 0), 0);
    l.shard_started(started(0, "p", 2), 0);
    let pending = l.pending_tasks(0);
    let waiting = pending
        .iter()
        .filter(|t| !t.executing)
        .map(|t| t.age_ms)
        .max();
    assert_eq!(
        l.task_load(25),
        (pending.len(), waiting.map_or(0, |age| age + 25)),
        "the count listed and the longest wait, without listing"
    );
    assert!(pending.len() > 1);
    assert_eq!(
        pending
            .iter()
            .find(|t| !t.executing)
            .map(|t| t.source.as_str()),
        Some(
            "shard-started StartedShardEntry{shardId [[i][0]], allocationId [r], \
             primary term [0], message [after recovery]}"
        )
    );
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(
        taken(&calls),
        [
            "started i/i-uuid/1/q",
            "started i/i-uuid/0/r,i/i-uuid/0/m2",
            "reroute reroute after starting shards at 0",
        ]
    );
    assert_eq!(applied(&seen), [(7, 10), (8, 10), (9, 9)]);
    assert!(failed_tasks(&seen).is_empty());
}

#[test]
fn a_started_primary_of_an_earlier_term_is_stale() {
    let (mut l, calls) = leader_with(false, &[], 16);
    l.shard_started(started(1, "q", 1), 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(applied(&seen).is_empty(), "nothing changed");
    assert!(taken(&calls).is_empty());
    l.shard_started(started(1, "q", 2), 0);
    let _ = settle(&mut l, 0, &[]);
    assert_eq!(
        taken(&calls),
        [
            "started i/i-uuid/1/q",
            "reroute reroute after starting shards at 0"
        ]
    );
    // A request of no term is not checked.
    l.shard_started(started(1, "q", 0), 0);
    let _ = settle(&mut l, 0, &[]);
    assert_eq!(
        taken(&calls).first().map(String::as_str),
        Some("started i/i-uuid/1/q")
    );
}

#[test]
fn a_started_copy_of_another_index_uuid_is_found_by_name_with_no_term_check() {
    let (mut l, calls) = leader_with(false, &[], 16);
    let mut entry = started(1, "q", 1);
    entry.shard.index.uuid = "other".into();
    l.shard_started(entry, 0);
    let _ = settle(&mut l, 0, &[]);
    assert_eq!(
        taken(&calls).first().map(String::as_str),
        Some("started i/i-uuid/1/q"),
        "the routing table names the copy; no metadata, no term check"
    );
}

#[test]
fn failed_copies_fail_in_a_batch_and_stale_ids_leave_the_in_sync_set() {
    let (mut l, calls) = leader_with(true, &[], 16);
    l.shard_failed(failed("r", 0), 1, 0);
    l.shard_failed(failed("m2", 2), 2, 0);
    l.shard_failed(failed("gone", 2), 3, 0);
    l.shard_failed(failed("never", 2), 4, 0);
    l.shard_failed(failed("r", 1), 5, 0);
    let mut unknown = failed("r", 0);
    unknown.shard.index.uuid = "other".into();
    l.shard_failed(unknown, 6, 0);
    // Missed by no write, a copy gone stays in sync.
    let mut unsynced = failed("old", 0);
    unsynced.mark_as_stale = false;
    l.shard_failed(unsynced, 7, 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(
        taken(&calls),
        [
            "failed i/i-uuid/0/r@d1! boom",
            "failed i/i-uuid/0/m2@d1! boom,stale i/i-uuid/0/gone",
            "reroute [1] unassigned shards after failing shards at 0",
        ]
    );
    let no_longer = TaskFailure::Exception {
        exception: "NoLongerPrimaryShardException",
        message: "primary term [1] did not match current primary term [2]".into(),
    };
    assert_eq!(
        answered(&seen),
        // A refused task is answered at once, before its batch publishes.
        [
            (1, Ok(())),
            (5, Err(no_longer)),
            (2, Ok(())),
            (3, Ok(())),
            (4, Ok(())),
            (6, Ok(())),
            (7, Ok(())),
        ]
    );
    assert_eq!(applied(&seen), [(7, 11), (8, 11), (9, 9)]);
}

#[test]
fn a_failed_batch_with_nothing_to_fail_is_answered_without_a_state() {
    let (mut l, calls) = leader_with(true, &[], 16);
    l.shard_failed(failed("never", 2), 1, 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(answered(&seen), [(1, Ok(()))]);
    assert!(applied(&seen).is_empty());
    assert!(taken(&calls).is_empty());
}

#[test]
fn failing_shards_with_none_left_unassigned_asks_no_reroute() {
    let (mut l, calls) = leader_with(false, &[], 16);
    l.shard_failed(failed("r", 0), 1, 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(taken(&calls), ["failed i/i-uuid/0/r@d1! boom"]);
    assert_eq!(applied(&seen), [(7, 11)]);
}

#[test]
fn a_failed_round_fails_the_tasks_that_named_a_copy() {
    let (mut l, calls) = leader_with(true, &["failed", "started"], 16);
    // A reroute in flight, so each kind's requests run as one batch.
    l.reroute("hold", Priority::Normal, 0);
    l.shard_failed(failed("r", 0), 1, 0);
    l.shard_failed(failed("never", 2), 2, 0);
    l.shard_failed(failed("r", 1), 3, 0);
    let seen = settle(&mut l, 0, &[]);
    let no_longer = TaskFailure::Exception {
        exception: "NoLongerPrimaryShardException",
        message: "primary term [1] did not match current primary term [2]".into(),
    };
    assert_eq!(
        answered(&seen),
        [
            (1, Err(refused("failed failed"))),
            (2, Ok(())),
            (3, Err(no_longer))
        ]
    );
    assert_eq!(applied(&seen), [(7, 9)], "only the reroute published");
    assert_eq!(
        taken(&calls),
        ["reroute hold at 0", "failed i/i-uuid/0/r@d1! boom"]
    );
    l.reroute("again", Priority::Normal, 0);
    l.shard_started(started(0, "r", 0), 0);
    l.shard_started(started(0, "never", 0), 0);
    let seen = settle(&mut l, 0, &[]);
    let failures = failed_tasks(&seen);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0]
            .0
            .starts_with("shard-started StartedShardEntry{shardId [[i][0]], allocationId [r]")
    );
    assert_eq!(failures[0].1, refused("started failed"));
}

#[test]
fn a_leader_that_handed_the_role_on_asks_no_follow_up_reroute() {
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![peer("d0", false), peer("d1", false), peer("j1", true)],
            edit: |s| indexed(s, true),
            ..Setup::default()
        },
        &[],
    );
    l.shard_started(started(0, "r", 0), 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(
        seen.iter()
            .any(|e| matches!(e, LeaderEffect::Abdicated { .. }))
    );
    assert_eq!(taken(&calls), ["started i/i-uuid/0/r"]);
    assert!(l.pending_tasks(0).is_empty());
}

#[test]
fn shard_requests_past_the_bound_are_refused_by_it() {
    let (mut l, _calls) = leader_with(true, &[], 1);
    l.shard_failed(failed("r", 0), 1, 0);
    // The first batch publishes; this one fills the queue.
    l.shard_failed(failed("m2", 0), 2, 0);
    l.shard_failed(failed("gone", 2), 3, 0);
    l.shard_started(started(0, "r", 0), 0);
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        seen.push(effect);
    }
    let bound = "the cluster-manager task queue holds at most [1] tasks";
    assert_eq!(
        answered(&seen),
        [(3, Err(TaskFailure::FailedToCommit(bound.into())))]
    );
    let failures = failed_tasks(&seen);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].1, TaskFailure::Refused(bound.into()));
}

#[test]
fn not_leading_a_failed_shard_is_refused_and_a_started_one_dropped() {
    let (mut l, calls) = leader_with(true, &[], 16);
    l.step_down("a later term");
    while l.poll().is_some() {}
    l.shard_started(started(0, "r", 0), 0);
    l.shard_failed(failed("r", 0), 1, 0);
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        seen.push(effect);
    }
    assert_eq!(answered(&seen), [(1, Err(TaskFailure::NotClusterManager))]);
    assert_eq!(seen.len(), 1);
    assert!(taken(&calls).is_empty());
}

#[test]
fn the_follow_up_reroute_runs_at_the_set_priority() {
    let (mut l, _calls) = leader_with(true, &[], 16);
    l.set_settings(LeaderSettings {
        shard_state_reroute_priority: Priority::High,
        ..LeaderSettings::default()
    });
    l.shard_started(started(0, "r", 0), 0);
    l.shard_started(started(0, "m2", 0), 0);
    // `d0` never answers: each publication ends at its time-out.
    let _ = settle(&mut l, 0, &["d0"]);
    l.wake(30_000);
    let _ = settle(&mut l, 30_000, &["d0"]);
    // The second batch is in flight; the first one's reroute waits.
    let pending: Vec<_> = l
        .pending_tasks(30_000)
        .iter()
        .filter(|t| !t.executing)
        .map(|t| (t.source.clone(), t.priority))
        .collect();
    assert_eq!(
        pending,
        [(
            "cluster_reroute(reroute after starting shards)".to_owned(),
            Priority::High
        )]
    );
}
