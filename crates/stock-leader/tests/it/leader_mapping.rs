use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::map::{Map, Set};
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;
use oss_stock_cluster_state::{ClusterState, SettingValue, Settings};
use oss_stock_leader::{LeaderEffect, MappingFailure, Priority, TaskFailure};
use oss_stock_mapping::Kind;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::mapping::PutMappingRequest;
use oss_stock_wire::search::context::IndicesOptions;
use oss_stock_wire::shard::Index;
use oss_transport::stream::TaskId;

use crate::leader_sim::{L, Setup, leader, peer, settle};

pub(crate) const UUID: &str = "i-uuid";

pub(crate) fn setting(settings: &mut Settings, key: &str, value: &str) {
    settings
        .0
        .insert(key.into(), SettingValue::String(value.into()));
}

/// Index `i`, with no mapping yet.
pub(crate) fn indexed(s: &mut ClusterState) {
    let mut settings = Settings::default();
    setting(&mut settings, "index.uuid", UUID);
    setting(&mut settings, "index.number_of_shards", "1");
    setting(&mut settings, "index.number_of_replicas", "0");
    setting(&mut settings, "index.version.created", "137287827");
    let metadata = IndexMetadata {
        name: "i".into(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings,
        mappings: Map::new(),
        aliases: Map::new(),
        custom_data: Map::new(),
        in_sync_allocation_ids: Map::new(),
        rollover_infos: Map::new(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms: Map::new(),
    };
    s.metadata.indices.insert("i".into(), Arc::new(metadata));
}

pub(crate) fn mapped(edit: fn(&mut ClusterState), limit: usize) -> L {
    leader(Setup {
        nodes: vec![peer("d0", false), peer("d1", false)],
        edit,
        limit,
        ..Setup::default()
    })
}

/// An `auto_put` as a data node sends it, waiting `ack_ms` for acks.
pub(crate) fn auto_put(source: &str, ack_ms: i64) -> PutMappingRequest {
    PutMappingRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        timeout: TimeValue::millis(ack_ms),
        indices: Vec::new(),
        options: IndicesOptions {
            options: 0,
            expand_wildcards: 0b11,
        },
        source: source.into(),
        concrete_index: Some(Index {
            name: "i".into(),
            uuid: UUID.into(),
        }),
        origin: Some(String::new()),
        write_index_only: false,
    }
}

pub(crate) const FIELD_A: &str = r#"{"_doc":{"properties":{"a":{"type":"keyword"}}}}"#;
pub(crate) const FIELD_B: &str = r#"{"_doc":{"properties":{"b":{"type":"long"}}}}"#;

/// The mapping answers among `effects`, by call.
pub(crate) fn answers(effects: &[LeaderEffect<u32>]) -> Vec<(u32, Result<bool, MappingFailure>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::MappingAnswer { call, result } => Some((*call, result.clone())),
            _ => None,
        })
        .collect()
}

fn published(effects: &[LeaderEffect<u32>]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, LeaderEffect::Apply { .. }))
        .count()
}

fn index_of(l: &L) -> IndexMetadata {
    IndexMetadata::clone(l.state().metadata.indices.get("i").unwrap())
}

pub(crate) fn exception(failure: &MappingFailure) -> (&str, &str) {
    match failure {
        MappingFailure::Task(TaskFailure::Exception { exception, message }) => (exception, message),
        MappingFailure::Mapping(failure) => (failure.kind.java_name(), &failure.message),
        other => panic!("not an exception: {other:?}"),
    }
}

#[test]
fn a_data_nodes_update_merges_as_the_mapping_crate_does_and_answers_false_at_commit() {
    let mut l = mapped(indexed, 16);
    let before = index_of(&l);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    let pending = l.pending_tasks(0);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].source, "put-mapping [i/i-uuid]");
    assert_eq!(pending[0].priority, Priority::High);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(
        answers(&seen),
        [(1, Ok(false))],
        "no time left at the commit"
    );
    let expected = oss_stock_mapping::put_mapping(&[&before], FIELD_A.as_bytes(), 16 << 20)
        .unwrap()
        .unwrap();
    assert_eq!(index_of(&l), expected[0].index);
    assert_eq!(published(&seen), 1);
}

#[test]
fn with_time_left_the_answer_waits_for_every_nodes_ack() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(answers(&seen), [(1, Ok(true))]);

    // A node that never answers: false once the ack timeout passes.
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 2, 10);
    let seen = settle(&mut l, 10, &["d1"]);
    assert!(answers(&seen).is_empty(), "d1 has not acked");
    assert_eq!(l.next_wake_ms(), Some(5_010));
    l.wake(5_009);
    assert!(answers(&settle(&mut l, 5_009, &[])).is_empty());
    l.wake(5_010);
    assert_eq!(answers(&settle(&mut l, 5_010, &[])), [(2, Ok(false))]);
}

#[test]
fn a_node_failing_to_apply_makes_the_answer_false() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let term = l.coordination().current_term();
                let answer = crate::leader_sim::accepted(term, *version, None);
                l.publish_response(to, *version, answer, 0);
            }
            LeaderEffect::Commit { to, version, .. } => {
                let result = if to.id == "d1" {
                    Err("boom".into())
                } else {
                    Ok(())
                };
                l.commit_response(to, *version, result, 0);
            }
            LeaderEffect::Apply { version, .. } => l.applied(*version, 0),
            _ => {}
        }
        seen.push(effect);
    }
    assert_eq!(answers(&seen), [(1, Ok(false))]);
}

#[test]
fn an_update_that_changes_nothing_answers_true_without_publishing() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    let _ = settle(&mut l, 0, &[]);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 2, 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(answers(&seen), [(2, Ok(true))]);
    assert_eq!(published(&seen), 0);
}

#[test]
fn a_batch_merges_each_task_over_the_last_and_a_bad_one_fails_alone() {
    let mut l = mapped(indexed, 16);
    // The first publishes alone; the rest queue behind it as one batch.
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 2, 0);
    l.auto_put_mapping(
        auto_put(r#"{"_doc":{"properties":{"a":{"type":"long"}}}}"#, 0),
        3,
        0,
    );
    l.auto_put_mapping(
        auto_put(r#"{"_doc":{"properties":{"c":{"type":"date"}}}}"#, 0),
        4,
        0,
    );
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(published(&seen), 2);
    let got = answers(&seen);
    assert_eq!(got.len(), 4);
    let failed: Vec<_> = got.iter().filter(|(_, r)| r.is_err()).collect();
    assert_eq!(failed.len(), 1);
    let (call, Err(failure)) = failed[0] else {
        unreachable!()
    };
    assert_eq!(*call, 3);
    assert!(
        matches!(failure, MappingFailure::Mapping(_)),
        "the merge's own failure, with its cause: {failure:?}"
    );
    assert_eq!(
        exception(failure),
        (
            "IllegalArgumentException",
            "mapper [a] cannot be changed from type [keyword] to [long]"
        )
    );
    let mapping = index_of(&l);
    assert_eq!(mapping.mapping_version, 4, "three changes, one each");
}

#[test]
fn an_unknown_index_or_uuid_is_not_found() {
    let mut l = mapped(indexed, 16);
    let mut wrong = auto_put(FIELD_A, 0);
    wrong.concrete_index = Some(Index {
        name: "i".into(),
        uuid: "other".into(),
    });
    l.auto_put_mapping(wrong, 1, 0);
    let mut missing = auto_put(FIELD_A, 0);
    missing.concrete_index = Some(Index {
        name: "j".into(),
        uuid: UUID.into(),
    });
    l.auto_put_mapping(missing, 2, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    assert_eq!(got.len(), 2);
    for (call, result) in &got {
        let name = if *call == 1 { "i" } else { "j" };
        let failure = result.as_ref().unwrap_err();
        assert_eq!(
            exception(failure),
            (
                "IndexNotFoundException",
                format!("no such index [{name}]").as_str()
            )
        );
    }
}

#[test]
fn requests_refused_before_they_are_queued() {
    let mut l = mapped(indexed, 16);
    let mut empty = auto_put("", 0);
    empty.indices.push("x".into());
    l.auto_put_mapping(empty, 1, 0);
    let mut no_index = auto_put(FIELD_A, 0);
    no_index.concrete_index = None;
    l.auto_put_mapping(no_index, 2, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    assert_eq!(
        exception(got[0].1.as_ref().unwrap_err()),
        (
            "IllegalArgumentException",
            "Validation Failed: 1: mapping source is empty;2: either concrete index or unresolved \
             indices can be set, concrete index: [[i/i-uuid]] and indices: [x];"
        )
    );
    assert_eq!(
        exception(got[1].1.as_ref().unwrap_err()),
        ("IllegalArgumentException", "concrete index missing")
    );
    assert!(l.pending_tasks(0).is_empty());
}

fn blocked(s: &mut ClusterState) {
    indexed(s);
    let block = ClusterBlock {
        id: 5,
        uuid: None,
        description: "index read-only (api)".into(),
        levels: vec![2, 3],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".into(),
        allow_release_resources: false,
    };
    s.blocks
        .indices
        .insert("i".into(), Set::from_vec(vec![block]));
}

fn composite(s: &mut ClusterState) {
    indexed(s);
    let index = s.metadata.indices.make_mut("i").unwrap();
    setting(&mut index.settings, "index.composite_index", "true");
}

fn throttled(s: &mut ClusterState) {
    indexed(s);
    let key = "cluster_manager.throttling.thresholds.put-mapping.value";
    setting(&mut s.metadata.persistent_settings, key, "1");
}

#[test]
fn blocked_and_composite_indices_are_refused_by_name() {
    let mut l = mapped(blocked, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    let (kind, message) = exception(got[0].1.as_ref().unwrap_err());
    assert_eq!(kind, Kind::Unsupported.java_name());
    assert!(message.contains("metadata_write block"), "{message}");

    let mut l = mapped(composite, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    let (kind, message) = exception(got[0].1.as_ref().unwrap_err());
    assert_eq!(kind, Kind::Unsupported.java_name());
    assert!(message.contains("composite index [i]"), "{message}");
}

#[test]
fn a_threshold_throttles_and_a_full_queue_fails_to_commit() {
    let mut l = mapped(throttled, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 2, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 3, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    let throttled: Vec<_> = got
        .iter()
        .filter_map(|(call, r)| r.as_ref().err().map(|f| (*call, exception(f))))
        .collect();
    assert_eq!(
        throttled,
        [(
            3,
            (
                "ClusterManagerThrottlingException",
                "Throttling Exception : Limit exceeded for put-mapping"
            )
        )],
        "the first publishes, the second waits queued, the third passes the threshold"
    );

    let mut l = mapped(indexed, 1);
    l.auto_put_mapping(auto_put(FIELD_A, 0), 1, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 2, 0);
    l.auto_put_mapping(auto_put(FIELD_B, 0), 3, 0);
    let got = answers(&settle(&mut l, 0, &[]));
    assert!(matches!(
        got.iter().find(|(c, _)| *c == 3),
        Some((_, Err(MappingFailure::Task(TaskFailure::FailedToCommit(_)))))
    ));
}

#[test]
fn stepping_down_answers_every_call_and_a_follower_refuses() {
    let mut l = mapped(indexed, 16);
    l.auto_put_mapping(auto_put(FIELD_A, 5_000), 1, 0);
    // Committed but d1 never acks; then one more waits behind it.
    let _ = settle(&mut l, 0, &["d1"]);
    l.auto_put_mapping(auto_put(FIELD_B, 5_000), 2, 0);
    l.step_down("a later term");
    let got = answers(&settle(&mut l, 0, &[]));
    assert_eq!(got.len(), 2, "each call answered once: {got:?}");
    assert!(got.contains(&(1, Ok(false))), "{got:?}");
    assert!(
        got.iter().any(|(c, r)| *c == 2
            && matches!(r, Err(MappingFailure::Task(TaskFailure::NotClusterManager)))),
        "{got:?}"
    );
    l.auto_put_mapping(auto_put(FIELD_B, 0), 3, 0);
    assert_eq!(
        answers(&settle(&mut l, 0, &[])),
        [(3, Err(MappingFailure::Task(TaskFailure::NotClusterManager)))]
    );
}
