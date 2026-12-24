//! Fields read in the wrong order still write back the same bytes: these
//! pin decoded custom values to what a stock 3.10.0 node was given
//! (`fixtures/stock-3.10.0/customs/tools/scenario.sh` and the synth
//! programs beside it).

use super::fixture_tests::{decode, read, root, scope_dir};
use super::registry;
use crate::ctx::WireCtx;
use crate::custom::CustomScope;
use crate::wire::generic::GenericValue;
use oss_transport::version::WireVersion;
use std::fs;

/// One recorded custom, decoded as its model.
fn model<T: super::value::Value>(scope: CustomScope, file: &str) -> T {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let path = root()
        .join(scope_dir(scope))
        .join(T::NAME)
        .join(format!("{file}.bin"));
    let custom = decode(scope, T::NAME, &read(&path), &ctx);
    custom.as_any().downcast_ref::<T>().unwrap().clone()
}

#[test]
fn decoded_fields_are_the_values_the_node_was_given() {
    use super::{graveyard, in_progress, pipelines, repositories, routing, views, workload};
    use CustomScope::{ClusterState, Metadata};

    let repos: repositories::Repositories = model(Metadata, "full-1002");
    let plain = &repos.repositories[0];
    assert_eq!((plain.name.as_str(), plain.kind.as_str()), ("plain", "fs"));
    assert_eq!((plain.generation, plain.pending_generation), (4, 5));
    assert_eq!(plain.settings.get("location"), Some("/r"));
    let crypto = repos.repositories[1].crypto.as_ref().unwrap();
    assert_eq!(crypto.key_provider_name, "kp");
    assert_eq!(crypto.key_provider_type, "aws-kms");
    assert_eq!(crypto.settings.get("key_arn"), Some("arn:k"));

    let graveyard: graveyard::Graveyard = model(Metadata, "full-62");
    let names: Vec<&str> = graveyard
        .tombstones
        .iter()
        .map(|t| t.index.name.as_str())
        .collect();
    assert_eq!(names.last(), Some(&"r-idx"));
    assert!(names.contains(&"idx"));
    assert!(
        graveyard
            .tombstones
            .iter()
            .all(|t| t.delete_date_millis > 1_700_000_000_000)
    );

    let ingest: pipelines::IngestPipelines = model(Metadata, "full-14");
    let p1 = ingest.pipelines.get("p1").unwrap();
    assert_eq!(p1.media_type, "application/json; charset=UTF-8");
    assert!(String::from_utf8_lossy(&p1.config).contains("one changed"));
    assert!(ingest.pipelines.get("p2").is_none());

    let scripts: pipelines::StoredScripts = model(Metadata, "full-20");
    assert_eq!(scripts.scripts.get("t1").unwrap().lang, "mustache");
    assert!(scripts.scripts.get("s1").is_none());

    let decommission: routing::Decommission = model(Metadata, "full-2");
    assert_eq!(
        (decommission.attribute.as_str(), decommission.value.as_str()),
        ("zone", "zone-c")
    );
    assert_eq!(
        (
            decommission.status.as_str(),
            decommission.request_id.as_str()
        ),
        ("in_progress", "req-1")
    );

    let weights: routing::WeightedRouting = model(Metadata, "full-34");
    assert_eq!((weights.attribute.as_str(), weights.version), ("zone", 1));

    let views: views::Views = model(Metadata, "full-2");
    let v2 = views.views.get("v2").unwrap();
    assert_eq!((v2.created_at, v2.modified_at), (-5, 1_700_000_001_000));
    assert_eq!(v2.description, None);
    assert_eq!(views.views.get("v1").unwrap().targets, ["app-*", "logs-*"]);

    let groups: workload::WorkloadGroups = model(Metadata, "full-1");
    let g1 = groups.groups.get("g1id").unwrap();
    assert_eq!((g1.name.as_str(), g1.id.as_str()), ("analytics", "g1id"));
    assert_eq!(g1.resiliency_mode.as_deref(), Some("enforced"));
    assert_eq!(g1.resource_limits.get("cpu"), Some(&0.4_f64.to_bits()));

    let restores: in_progress::Restores = model(ClusterState, "full-1002");
    let restore = restores.entries.get("r-uuid").unwrap();
    assert_eq!(restore.snapshot.repository, "repo1");
    assert_eq!(
        (restore.snapshot.id.name.as_str(), restore.state),
        ("s1", 3)
    );
    let failed = restore.shards.iter().find(|(s, _)| s.id == 1).unwrap();
    assert_eq!(failed.0.index.name, "i");
    assert_eq!(failed.1.node_id.as_deref(), Some("node-b"));
    assert_eq!(failed.1.reason.as_deref(), Some("disk full"));

    let deletions: in_progress::Deletions = model(ClusterState, "full-57");
    let deletion = &deletions.entries[0];
    assert_eq!(deletion.repository, "repo1");
    assert_eq!(deletion.snapshots[0].name, "snap2");

    let cleanups: in_progress::Cleanups = model(ClusterState, "full-59");
    assert_eq!(cleanups.entries[0].repository, "repo1");
}

#[test]
fn snapshots_and_tasks_decode_to_the_values_the_node_was_given() {
    use super::replication_tasks::{
        IndexReplicationState, ShardReplicationState, TaskParams, TaskState,
    };
    use super::{snapshots, tasks};

    // `tools/scenario.sh`: snap1 of `idx` (2 shards) into repo1, with user
    // metadata, then a clone of it as snap3.
    let snaps: snapshots::Snapshots = model(CustomScope::ClusterState, "full-39");
    let entry = &snaps.entries[0];
    assert_eq!(entry.snapshot.repository, "repo1");
    assert_eq!(entry.snapshot.id.name, "snap1");
    assert!(entry.include_global_state);
    assert_eq!(entry.indices[0].name, "idx");
    assert_eq!(entry.shards.len(), 2);
    assert_eq!(entry.version, 137_317_827);
    assert!(entry.source.is_none());
    assert!(!entry.partial);
    assert_eq!(entry.state, 1, "STARTED");
    assert_eq!(entry.indices[0].id, "7Mhje6_ZQWqPP8Xz7BkF7g");
    assert_eq!(entry.start_time, 1_798_150_983_802);
    assert_eq!(entry.repository_state_id, -1);
    assert_eq!(
        entry.user_metadata,
        GenericValue::Map {
            tag: 9,
            entries: vec![("by".to_owned(), GenericValue::String("rec".to_owned()))],
        }
    );
    let (first, status) = entry.shards.iter().next().unwrap();
    assert_eq!((first.index.name.as_str(), first.id), ("idx", 0));
    assert_eq!(status.node_id.as_deref(), Some("xd-mhbaSSzGRew7T5f79HQ"));
    assert_eq!(status.state, 0, "INIT");
    assert_eq!(status.generation.as_deref(), Some("_new"));
    assert_eq!(status.reason, None);
    // Once shard 0 succeeds, its generation is the uuid it wrote.
    let done: snapshots::Snapshots = model(CustomScope::ClusterState, "full-41");
    let (_, status) = done.entries[0].shards.iter().next().unwrap();
    assert_eq!(status.state, 2, "SUCCESS");
    assert_eq!(status.generation.as_deref(), Some("oiuTFpOsR4WSXiThOQ-_4A"));
    // A clone's shards are keyed by repository shard id.
    let cloning: snapshots::Snapshots = model(CustomScope::ClusterState, "full-66");
    let (key, status) = cloning.entries[0].clones.iter().next().unwrap();
    assert_eq!((key.index.name.as_str(), key.shard), ("idx", 0));
    assert_eq!(key.index.id, "7Mhje6_ZQWqPP8Xz7BkF7g");
    assert_eq!(status.state, 2);
    assert_eq!(status.generation.as_deref(), Some("nkWI50dFT16s7y9-XCY6mg"));
    let clone = snaps_with_source();
    assert_eq!(clone.source.as_ref().unwrap().name, "snap1");
    assert_eq!(clone.snapshot.id.name, "snap3");
    assert_eq!(clone.repository_state_id, 2);

    // `tools/fixture/SynthTasks.java`.
    let t3: tasks::PersistentTasks = model(CustomScope::Metadata, "full-3");
    let index = t3.tasks.get("replication:index:follower-idx").unwrap();
    assert!(matches!(
        &index.params,
        TaskParams::IndexReplication { leader_alias, follower_index, .. }
            if leader_alias == "leader-cluster" && follower_index == "follower-idx"
    ));
    let Some(TaskState::IndexReplication(IndexReplicationState::Failed { shards, error })) =
        &index.state
    else {
        panic!("{:?}", index.state);
    };
    assert_eq!(error, "shard 0 failed");
    assert_eq!(shards.iter().next().unwrap().0.index.name, "follower-idx");
    let shard = t3.tasks.get("replication:0").unwrap();
    let Some(TaskState::ShardReplication(ShardReplicationState::Failed(failure))) = &shard.state
    else {
        panic!("{:?}", shard.state);
    };
    let message = failure.summary.as_ref().unwrap().message.as_deref();
    assert!(
        message.unwrap().ends_with("leader shard gone"),
        "{message:?}"
    );
    assert_eq!(shard.executor_node.as_deref(), Some("node-a"));
    assert!(t3.tasks.get("autofollow-task").is_none());
    let t1: tasks::PersistentTasks = model(CustomScope::Metadata, "full-1");
    let auto = t1.tasks.get("autofollow-task").unwrap();
    assert_eq!(auto.executor_node, None);
    assert_eq!(auto.explanation, "waiting for a node");
}

/// The recorded snapshot entry that is a clone (it has a source).
fn snaps_with_source() -> super::snapshots::SnapshotEntry {
    let dir = root().join("cluster/snapshots");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().to_owned())
        .filter(|n| n.starts_with("full-"))
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|f| {
            model::<super::snapshots::Snapshots>(
                CustomScope::ClusterState,
                f.trim_end_matches(".bin"),
            )
            .entries
        })
        .find(|e| e.source.is_some())
        .unwrap()
}

#[test]
fn templates_and_data_streams_decode_to_the_values_the_node_was_given() {
    use super::{data_streams, templates};

    // `tools/scenario.sh`: ct1 with settings, a mapping, an alias, version 3
    // and `_meta`; ct2 with settings only.
    let components: templates::ComponentTemplates = model(CustomScope::Metadata, "full-22");
    let ct1 = components.templates.get("ct1").unwrap();
    let settings = ct1.template.settings.as_ref().unwrap();
    assert!(settings.0.get("index.number_of_shards").is_some());
    assert!(ct1.template.mappings.is_some());
    let aliases = ct1.template.aliases.as_ref().unwrap();
    assert_eq!(aliases.get("al").unwrap().alias, "al");
    assert_eq!(ct1.version, Some(3));
    assert_eq!(
        ct1.metadata,
        Some(GenericValue::Map {
            tag: 10,
            entries: vec![("k".to_owned(), GenericValue::String("v".to_owned()))],
        })
    );
    let ct2 = components.templates.get("ct2").unwrap();
    assert!(ct2.template.mappings.is_none() && ct2.template.aliases.is_none());
    assert_eq!((ct2.version, &ct2.metadata), (None, &None));

    // it1 composes both with priority 5, version 2 and a data stream; it2
    // has its own template with a filtered, routed alias.
    let composable: templates::ComposableTemplates = model(CustomScope::Metadata, "full-24");
    let it1 = composable.templates.get("it1").unwrap();
    assert_eq!(it1.index_patterns, ["logs-*"]);
    assert!(it1.template.is_none());
    assert_eq!(
        it1.composed_of.as_deref(),
        Some(&["ct1".to_owned(), "ct2".to_owned()][..])
    );
    assert_eq!((it1.priority, it1.version), (Some(5), Some(2)));
    assert_eq!(it1.data_stream, Some(None));
    assert!(it1.context.is_none());
    let it2 = composable.templates.get("it2").unwrap();
    assert_eq!(it2.index_patterns, ["x-*"]);
    assert_eq!(it2.metadata, GenericValue::Null);
    assert_eq!(it2.data_stream, None);
    let template = it2.template.as_ref().unwrap();
    let xa = template.aliases.as_ref().unwrap().get("xa").unwrap();
    assert!(xa.filter.is_some());
    assert_eq!(xa.index_routing.as_deref(), Some("1"));

    // logs-app after one rollover.
    let streams: data_streams::DataStreams = model(CustomScope::Metadata, "full-32");
    let app = streams.data_streams.get("logs-app").unwrap();
    assert_eq!(app.timestamp_field, "@timestamp");
    assert_eq!(app.generation, 2);
    assert_eq!(app.indices.len(), 2);
    assert_eq!(app.indices[1].name, ".ds-logs-app-000002");
    assert_eq!(app.indices[1].uuid, "tpHORrRPSRij9Sv2IypTQg");
    assert!(streams.data_streams.get("logs-two").is_none());
}

#[test]
fn replication_customs_decode_to_the_values_the_plugin_was_given() {
    use super::replication::{BulkReplication, ReplicationStates};

    // `tools/fixture/SynthReplication.java`.
    let states: ReplicationStates = model(CustomScope::Metadata, "full-2");
    let a = states.details.get("follower-a").unwrap();
    assert_eq!(
        a.get("REPLICATION_LAST_KNOWN_OVERALL_STATE")
            .map(String::as_str),
        Some("PAUSED")
    );
    assert_eq!(
        a.get("leader_alias").map(String::as_str),
        Some("leader-cluster")
    );
    assert_eq!(a.get("leader_index").map(String::as_str), Some("leader-a"));
    let b = states.details.get("follower-b").unwrap();
    assert_eq!(b.get("leader_index").map(String::as_str), Some("leader-b"));
    let after: ReplicationStates = model(CustomScope::Metadata, "full-3");
    assert!(after.details.get("follower-a").is_none());

    let bulk: BulkReplication = model(CustomScope::Metadata, "full-2");
    let task = bulk.task.unwrap();
    assert_eq!(
        (
            task.task_id.as_str(),
            task.operation_type.as_str(),
            task.pattern.as_str()
        ),
        ("bulk-1", "START", "logs-*")
    );
    assert_eq!(task.start_time, 1_798_000_000_123);
    assert_eq!(
        (
            task.num_success,
            task.num_failed,
            task.num_pending,
            task.num_cancelled
        ),
        (4, 1, 2, 3)
    );
    assert_eq!(task.failed_indices[0].index, "logs-bad");
    assert_eq!(task.failed_indices[0].reason, "leader index missing");
    let done: BulkReplication = model(CustomScope::Metadata, "full-3");
    assert!(done.task.is_none());
}

#[test]
fn security_and_knn_customs_decode_to_the_values_the_plugins_were_given() {
    use super::plugins::{BlockedModels, Instant, Security};

    // `tools/fixture/SynthPlugins.java`.
    let security: Security = model(CustomScope::ClusterState, "full-2");
    assert_eq!(
        security.created,
        Instant {
            seconds: 1_798_000_000,
            nanos: 123_000_000
        }
    );
    let config = security
        .configuration
        .iter()
        .find(|c| c.config_type == 3)
        .unwrap();
    assert_eq!(config.hash, "hash-config-2");
    assert_eq!(
        config.last_modified,
        Some(Instant {
            seconds: 1_798_000_200,
            nanos: 0
        })
    );
    let roles = security
        .configuration
        .iter()
        .find(|c| c.config_type == 6)
        .unwrap();
    assert_eq!(
        (roles.hash.as_str(), roles.last_modified),
        ("hash-roles-1", None)
    );
    let tenants = security
        .configuration
        .iter()
        .find(|c| c.config_type == 8)
        .unwrap();
    assert_eq!(tenants.last_modified.unwrap().nanos, 7);

    let first: Security = model(CustomScope::ClusterState, "full-1");
    let config = first
        .configuration
        .iter()
        .find(|c| c.config_type == 3)
        .unwrap();
    assert_eq!(config.hash, "hash-config-1");
    assert_eq!(
        config.last_modified,
        Some(Instant {
            seconds: 1_798_000_100,
            nanos: 5
        })
    );

    let blocked: BlockedModels = model(CustomScope::Metadata, "full-2");
    let mut ids = blocked.model_ids.clone();
    ids.sort();
    assert_eq!(ids, ["model-2", "model-3", "model-4"]);
    let none: BlockedModels = model(CustomScope::Metadata, "full-3");
    assert!(none.model_ids.is_empty());
}
