//! The codecs against bytes a stock 3.10.0 node wrote: every custom it
//! recorded decodes and writes back byte for byte, every diff applies to
//! the custom before it and gives the one after, and every custom name its
//! registry holds is decoded or refused with a reason. The recording is
//! described in `fixtures/stock-3.10.0/customs/README.md`.

use std::fs;
use std::path::{Path, PathBuf};

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::{REFUSED, registry};
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomRegistry, CustomScope, read_keyed};
use crate::wire::generic::GenericValue;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/stock-3.10.0/customs")
}

fn scope_dir(scope: CustomScope) -> &'static str {
    match scope {
        CustomScope::Metadata => "metadata",
        CustomScope::ClusterState => "cluster",
    }
}

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

/// The recorded files of one custom: (version(s), bytes), by kind.
struct Recorded {
    full: Vec<(u64, Vec<u8>)>,
    diffs: Vec<(u64, u64, Vec<u8>)>,
}

fn recorded(dir: &Path) -> Recorded {
    let mut full = Vec::new();
    let mut diffs = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if let Some(v) = stem.strip_prefix("full-") {
            full.push((v.parse().unwrap(), read(&path)));
        } else if let Some(vs) = stem.strip_prefix("diff-") {
            let (a, b) = vs.split_once('-').unwrap();
            diffs.push((a.parse().unwrap(), b.parse().unwrap(), read(&path)));
        }
    }
    full.sort();
    diffs.sort();
    Recorded { full, diffs }
}

/// Every recorded custom name, by scope.
fn names(scope: CustomScope) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root().join(scope_dir(scope)))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

fn write(custom: &dyn Custom, ctx: &WireCtx<'_>) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 1 << 20);
    custom.write(&mut out, ctx).unwrap();
    buf
}

fn decode(scope: CustomScope, name: &str, bytes: &[u8], ctx: &WireCtx<'_>) -> Box<dyn Custom> {
    let mut input = Input::new(bytes);
    let custom =
        read_keyed(&mut input, scope, name, ctx).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    assert_eq!(input.remaining(), 0, "{name}: bytes left over");
    custom
}

fn check(scope: CustomScope, name: &str, registry: &CustomRegistry) {
    let ctx = WireCtx::new(WireVersion::SHELL, registry).unwrap();
    let rec = recorded(&root().join(scope_dir(scope)).join(name));
    assert!(!rec.full.is_empty(), "{name}: nothing recorded");
    for (v, bytes) in &rec.full {
        let custom = decode(scope, name, bytes, &ctx);
        assert_eq!(&write(custom.as_ref(), &ctx), bytes, "{name} full-{v}");
        assert!(custom.eq_custom(custom.clone_custom().as_ref()));
    }
    let codec = registry.codec(scope, name).unwrap();
    for (a, b, bytes) in &rec.diffs {
        let mut input = Input::new(bytes);
        let diff = codec.read_diff(&mut input, &ctx).unwrap();
        assert_eq!(input.remaining(), 0, "{name} diff-{a}-{b}: bytes left over");
        let mut again = Vec::new();
        diff.write(&mut Output::new(&mut again, 1 << 20), &ctx)
            .unwrap();
        assert_eq!(&again, bytes, "{name} diff-{a}-{b}");
        let _ = diff.minimal_supported_version();
        // The custom before is the last one recorded at or before `a`;
        // one in the state since before the recorder listened is the empty
        // custom, a zero count.
        let before = rec
            .full
            .iter()
            .rev()
            .find(|(v, _)| v <= a)
            .map_or(&[0_u8][..], |(_, bytes)| bytes);
        let after = rec.full.iter().find(|(v, _)| v == b).unwrap();
        let before = decode(scope, name, before, &ctx);
        let after = decode(scope, name, &after.1, &ctx);
        let applied = diff.clone_diff().apply(before.as_ref()).unwrap();
        assert!(
            applied.eq_custom(after.as_ref()),
            "{name} diff-{a}-{b} applied"
        );
    }
}

#[test]
fn every_recorded_custom_round_trips_and_its_diffs_apply() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            if registry.codec(scope, &name).is_ok() {
                check(scope, &name, &registry);
            } else {
                assert!(
                    REFUSED.iter().any(|(s, n, _)| *s == scope && *n == name),
                    "{name}: recorded but neither decoded nor refused"
                );
            }
        }
    }
}

#[test]
fn every_decoded_custom_has_recorded_bytes() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        let recorded = names(scope);
        for name in registry.names(scope) {
            assert!(recorded.iter().any(|n| n == name), "{name}: no fixture");
        }
    }
}

/// The custom names of a 3.10.0 node with every bundled plugin, as its
/// `NamedWriteableRegistry` held them.
fn registry_names(scope: CustomScope) -> Vec<String> {
    let class = match scope {
        CustomScope::Metadata => "org.opensearch.cluster.metadata.Metadata$Custom",
        CustomScope::ClusterState => "org.opensearch.cluster.ClusterState$Custom",
    };
    String::from_utf8(read(&root().join("registry.tsv")))
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(c, _)| *c == class)
        .map(|(_, n)| n.to_owned())
        .collect()
}

#[test]
fn every_name_a_stock_node_knows_is_decoded_or_refused_with_a_reason() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        let known = registry_names(scope);
        assert!(!known.is_empty());
        for name in &known {
            let decoded = registry.codec(scope, name).is_ok();
            let refused = REFUSED.iter().any(|(s, n, _)| *s == scope && n == name);
            assert!(
                decoded != refused,
                "{name}: decoded {decoded}, refused {refused}"
            );
        }
        // Nothing decoded or refused that a stock node does not write.
        for name in registry.names(scope) {
            assert!(
                known.iter().any(|n| n == name),
                "{name}: not a stock custom"
            );
        }
        for (_, name, _) in REFUSED.iter().filter(|(s, _, _)| *s == scope) {
            assert!(
                known.iter().any(|n| n == name),
                "{name}: not a stock custom"
            );
        }
    }
}

#[test]
fn every_truncation_of_a_recorded_custom_is_an_error() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            let Ok(codec) = registry.codec(scope, &name) else {
                continue;
            };
            let rec = recorded(&root().join(scope_dir(scope)).join(&name));
            for (_, bytes) in &rec.full {
                for end in 0..bytes.len() {
                    let mut input = Input::new(&bytes[..end]);
                    let full = codec.read(&mut input, &ctx);
                    assert!(
                        full.is_err() || input.remaining() == 0,
                        "{name} cut at {end}"
                    );
                    // A shorter read that succeeds must not be the whole value.
                    if let Ok(custom) = full {
                        assert_ne!(write(custom.as_ref(), &ctx), *bytes);
                    }
                }
            }
            for (_, _, bytes) in &rec.diffs {
                for end in 0..bytes.len() {
                    let mut input = Input::new(&bytes[..end]);
                    if let Ok(diff) = codec.read_diff(&mut input, &ctx) {
                        let mut again = Vec::new();
                        diff.write(&mut Output::new(&mut again, 1 << 20), &ctx)
                            .unwrap();
                        assert_ne!(again, *bytes, "{name} diff cut at {end}");
                    }
                }
            }
        }
    }
}

#[test]
fn every_corruption_of_a_recorded_custom_is_an_error_or_another_value() {
    // Flipping each byte must never panic: it is refused, or reads as a
    // different value.
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            let Ok(codec) = registry.codec(scope, &name) else {
                continue;
            };
            let rec = recorded(&root().join(scope_dir(scope)).join(&name));
            let fulls = rec.full.iter().take(2).map(|(_, b)| (b, true));
            let diffs = rec.diffs.iter().take(2).map(|(_, _, b)| (b, false));
            for (bytes, full) in fulls.chain(diffs) {
                for at in 0..bytes.len() {
                    for flip in [0x01_u8, 0x80, 0xff] {
                        let mut bad = bytes.clone();
                        bad[at] ^= flip;
                        let mut input = Input::new(&bad);
                        if full {
                            let _ = codec.read(&mut input, &ctx);
                        } else {
                            let _ = codec.read_diff(&mut input, &ctx);
                        }
                    }
                }
            }
        }
    }
}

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

/// Fields read in the wrong order still write back the same bytes: these
/// pin decoded values to what the node was given (`tools/scenario.sh`,
/// `tools/fixture/Synth.java`).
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
fn every_task_params_and_state_a_stock_node_knows_is_decoded() {
    use super::replication_tasks::{AUTO_FOLLOW, INDEX_REPLICATION, SHARD_REPLICATION};
    let tsv = String::from_utf8(read(&root().join("registry.tsv"))).unwrap();
    let names = |class: &str| -> Vec<String> {
        tsv.lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(c, _)| *c == class)
            .map(|(_, n)| n.to_owned())
            .collect()
    };
    let mut params = names("org.opensearch.persistent.PersistentTaskParams");
    params.sort();
    assert_eq!(params, [AUTO_FOLLOW, INDEX_REPLICATION, SHARD_REPLICATION]);
    let mut states = names("org.opensearch.persistent.PersistentTaskState");
    states.sort();
    assert_eq!(states, [INDEX_REPLICATION, SHARD_REPLICATION]);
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
