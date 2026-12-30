//! The member copies a snapshot-recovering primary's files off the data
//! plane's thread, from the recorded stock repository, before it opens.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, ByteRange, Emulator, SourceRoots};
use oss_format::ShardRef;
use oss_meta::SnapshotRestorer;
use oss_stock_cluster_state::customs::repositories::{CryptoMetadata, Repositories, Repository};
use oss_stock_cluster_state::routing::recovery::{IndexId, RecoverySource, SnapshotSource};
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_cluster_state::{ClusterState, Map, SettingValue, Settings};

use super::super::delta_head::tests::Heads;
use super::super::engine::{Engine, Prepared};
use super::super::plan::{Assigned, Ledger};
use super::super::support::{INDEX, Scripted, test_state};
use super::{COPY_RESERVED, CopyError, Job, MAX_RUNNING, Restoring, Sources, StillThere};

const LOCAL: &str = "rust-1";
const INDEX_ID: &str = "M3IuI3tpQ7mcpIwUIA1kfQ";
const SNAPSHOT: &str = "q6tlFJQcRUS97oE_eOaE7Q";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/snapshots/stock")
        .canonicalize()
        .unwrap()
}

fn source(repository: &str) -> SnapshotSource {
    SnapshotSource {
        restore_uuid: "restore-1".into(),
        repository: repository.into(),
        snapshot_name: "snap-1".into(),
        snapshot_uuid: SNAPSHOT.into(),
        version: 0,
        index: IndexId {
            name: "orders".into(),
            id: INDEX_ID.into(),
            shard_path_type: 0,
        },
        searchable: false,
        remote_store_shallow_copy: false,
        source_remote_store_repository: None,
        source_remote_translog_repository: None,
        pinned_timestamp: 0,
    }
}

fn repository(name: &str, location: &Path) -> Repository {
    let mut settings = Map::new();
    settings.insert(
        "location".to_owned(),
        SettingValue::String(location.display().to_string()),
    );
    Repository {
        name: name.into(),
        kind: "fs".into(),
        settings: Settings(settings),
        generation: 1,
        pending_generation: 1,
        crypto: None,
    }
}

/// The recorded state with shard 0 of `logs` an initializing primary here,
/// recovering from `recovery`, and the repository `repo` registered.
fn restoring_state(recovery: RecoverySource, repo: Repository) -> ClusterState {
    restoring_state_of("a0", recovery, repo)
}

fn restoring_state_of(id: &str, recovery: RecoverySource, repo: Repository) -> ClusterState {
    let mut s = test_state(3, LOCAL, &[(0, true, state::INITIALIZING, id)]);
    let mut index =
        std::sync::Arc::unwrap_or_clone(s.routing_table.indices.get(INDEX).unwrap().clone());
    let mut shard = index.shards.get(&0).unwrap().clone();
    shard.shards[0].recovery_source = Some(recovery);
    index.shards.insert(0, shard);
    s.routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    s.metadata.customs.insert(
        "repositories".to_owned(),
        Box::new(Repositories {
            repositories: vec![repo],
        }),
    );
    s
}

fn assigned(s: &ClusterState) -> Assigned {
    let mut ledger = Ledger::default();
    let steps = ledger.plan(s, LOCAL);
    steps
        .into_iter()
        .find_map(|step| match step {
            super::super::plan::Step::Open(a) => Some(a),
            _ => None,
        })
        .expect("an open step")
}

struct World {
    bucket: Arc<dyn BlobStore>,
    inner: Arc<Scripted>,
    engine: Restoring,
}

fn engine_over(
    bucket: &Arc<dyn BlobStore>,
    inner: &Arc<Scripted>,
    roots: &Path,
    still: StillThere,
) -> Restoring {
    Restoring::new(
        Arc::clone(inner) as Arc<dyn Engine>,
        SnapshotRestorer::new(Arc::clone(bucket), ""),
        Sources {
            roots: SourceRoots::parse(&roots.display().to_string(), ""),
            s3: None,
        },
        (still, Arc::new(Heads::default())),
    )
}

fn always() -> StillThere {
    Arc::new(|_: &str| true)
}

fn world(roots: &Path) -> World {
    world_with(roots, always())
}

fn world_with(roots: &Path, still: StillThere) -> World {
    let bucket: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let inner = Arc::new(Scripted::default());
    let engine = engine_over(&bucket, &inner, roots, still);
    World {
        bucket,
        inner,
        engine,
    }
}

/// Asks until the copy stops pending, at most ten seconds.
fn settle(engine: &Restoring, s: &ClusterState, a: &Assigned) -> Prepared {
    let until = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    loop {
        let answer = engine.prepare(s, a);
        if answer != Prepared::Pending || Instant::now() > until {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn manifest(w: &World, s: &ClusterState) -> bool {
    let a = assigned(s);
    let key = ShardRef {
        index: INDEX,
        uuid: &a.shard.index.uuid,
        shard: 0,
    }
    .manifest_key("")
    .unwrap();
    let mut seen = false;
    w.bucket
        .get(&key, ByteRange::Full, &mut [0u8; 64], &mut |_: &[u8]| {
            seen = true;
            Ok(())
        })
        .is_ok()
        && seen
}

/// A copy of the recorded repository under a fresh root: (root, repo).
fn repo_copy() -> (oss_testkit::TempDir, PathBuf) {
    let root = oss_testkit::TempDir::new("stock-restore-repo");
    let repo = root.path().canonicalize().unwrap().join("repo");
    copy_tree(&fixtures().join("repo"), &repo);
    (root, repo)
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn a_snapshot_recovering_primary_opens_only_once_its_files_landed() {
    let (root, repo) = repo_copy();
    let w = world(root.path());
    let s = restoring_state(
        RecoverySource::Snapshot(Box::new(source("stock"))),
        repository("stock", &repo),
    );
    let a = assigned(&s);
    assert_eq!(
        w.engine.prepare(&s, &a),
        Prepared::Pending,
        "the copy runs elsewhere"
    );
    assert_eq!(settle(&w.engine, &s, &a), Prepared::Ready);
    assert!(manifest(&w, &s), "the shard's manifest landed");
    // Asked again, as a member that restarted mid-restore is: the manifest
    // is this snapshot's, so nothing is copied again; with the shard's data
    // files gone from the repository, a copy would fail.
    let shard = repo.join(format!("indices/{INDEX_ID}/0"));
    for file in std::fs::read_dir(&shard).unwrap() {
        let file = file.unwrap();
        if file.file_name().to_string_lossy().starts_with("__") {
            std::fs::remove_file(file.path()).unwrap();
        }
    }
    let again = engine_over(&w.bucket, &w.inner, root.path(), always());
    assert_eq!(settle(&again, &s, &a), Prepared::Ready);
    assert!(
        w.inner.calls.lock().unwrap().is_empty(),
        "prepare opens nothing"
    );
}

#[test]
fn a_repository_outside_the_roots_fails_the_copy_and_lands_nothing() {
    let w = world(&std::env::temp_dir());
    let s = restoring_state(
        RecoverySource::Snapshot(Box::new(source("stock"))),
        repository("stock", &fixtures().join("repo")),
    );
    let a = assigned(&s);
    let Prepared::Failed(why) = settle(&w.engine, &s, &a) else {
        panic!("the copy fails");
    };
    assert!(!why.is_empty());
    assert!(!manifest(&w, &s));
}

#[test]
fn an_unknown_encrypted_or_shallow_source_fails_by_name_at_once() {
    let w = world(&fixtures());
    let repo = repository("stock", &fixtures().join("repo"));
    let unknown = restoring_state(
        RecoverySource::Snapshot(Box::new(source("other"))),
        repo.clone(),
    );
    let refused = |s: &ClusterState, word: &str| match w.engine.prepare(s, &assigned(s)) {
        Prepared::Failed(why) => assert!(why.contains(word), "{why}"),
        other => panic!("{other:?}"),
    };
    refused(&unknown, "not registered");
    let mut encrypted = repo.clone();
    encrypted.crypto = Some(CryptoMetadata {
        key_provider_name: "k".into(),
        key_provider_type: "aws-kms".into(),
        settings: Settings::default(),
    });
    refused(
        &restoring_state(
            RecoverySource::Snapshot(Box::new(source("stock"))),
            encrypted,
        ),
        "encrypted",
    );
    let mut shallow = source("stock");
    shallow.remote_store_shallow_copy = true;
    refused(
        &restoring_state(RecoverySource::Snapshot(Box::new(shallow)), repo.clone()),
        "shallow",
    );
    let mut layout = source("stock");
    layout.index.shard_path_type = 1;
    refused(
        &restoring_state(RecoverySource::Snapshot(Box::new(layout)), repo),
        "layout",
    );
}

#[test]
fn a_snapshot_into_an_ebs_or_unreadably_marked_index_fails_by_name_and_lands_nothing() {
    let w = world(&fixtures());
    let repo = repository("stock", &fixtures().join("repo"));
    for (key, word) in [
        ("oss_storage_ebs", "only into a hybrid index"),
        ("oss_storage_other", "storage marker"),
    ] {
        let mut s = restoring_state(
            RecoverySource::Snapshot(Box::new(source("stock"))),
            repo.clone(),
        );
        let mut index =
            std::sync::Arc::unwrap_or_clone(s.metadata.indices.get(INDEX).unwrap().clone());
        index.settings.0.insert(
            format!("index.routing.allocation.require.{key}"),
            SettingValue::String("true".to_owned()),
        );
        s.metadata.indices.insert_shared(INDEX.to_owned(), index);
        match settle(&w.engine, &s, &assigned(&s)) {
            Prepared::Failed(why) => assert!(why.contains(word), "{why}"),
            other => panic!("{key}: {other:?}"),
        }
        assert!(!manifest(&w, &s), "{key}: nothing landed");
    }
}

#[test]
fn a_primary_of_another_recovery_or_a_replica_is_never_copied() {
    let w = world(&fixtures());
    let repo = repository("stock", &fixtures().join("repo"));
    let s = restoring_state(RecoverySource::EmptyStore, repo);
    let a = assigned(&s);
    assert_eq!(w.engine.prepare(&s, &a), Prepared::Ready);
    let mut replica = a.clone();
    replica.copy.primary = false;
    let snap = restoring_state(
        RecoverySource::Snapshot(Box::new(source("stock"))),
        repository("stock", &fixtures().join("repo")),
    );
    assert_eq!(w.engine.prepare(&snap, &replica), Prepared::Ready);
    assert!(!manifest(&w, &snap), "nothing was copied");
}

#[test]
fn the_placement_guard_readies_only_copies_of_marked_indices() {
    use super::super::super::committed::Committed;
    use super::super::super::placement::{Placement, guard::guard};
    use super::super::support::Recorder;
    let inner = Arc::new(Scripted::default());
    *inner.prepared.lock().unwrap() = Some(Prepared::Pending);
    let placement = Placement::parse("hybrid", "").unwrap();
    let committed = Arc::new(Committed::default());
    let reporter = Arc::new(Recorder::default());
    let (engine, _) = guard(&placement, inner, &committed, reporter);
    let mut s = test_state(3, LOCAL, &[(0, true, state::INITIALIZING, "a0")]);
    let a = assigned(&s);
    assert_eq!(
        engine.prepare(&s, &a),
        Prepared::Ready,
        "a stock index's copy"
    );
    let mut index = std::sync::Arc::unwrap_or_clone(s.metadata.indices.get(INDEX).unwrap().clone());
    index.settings.0.insert(
        "index.routing.allocation.require.oss_storage_hybrid".to_owned(),
        SettingValue::String("true".to_owned()),
    );
    s.metadata.indices.insert_shared(INDEX.to_owned(), index);
    assert_eq!(
        engine.prepare(&s, &a),
        Prepared::Pending,
        "the inner engine's"
    );
}

fn snapshot_state() -> ClusterState {
    restoring_state(
        RecoverySource::Snapshot(Box::new(source("stock"))),
        repository("stock", &fixtures().join("repo")),
    )
}

/// Waits until the copy of shard 0 recorded an outcome.
fn finished(engine: &Restoring) {
    let until = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    while !engine
        .copier
        .jobs()
        .values()
        .any(|job| matches!(job, Job::Done(..)))
    {
        assert!(Instant::now() < until, "the copy did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_outcome_is_answered_once_and_only_to_the_allocation_it_was_for() {
    let w = world(Path::new("/nonexistent-root"));
    let s = snapshot_state();
    let a = assigned(&s);
    assert_eq!(w.engine.prepare(&s, &a), Prepared::Pending);
    finished(&w.engine);
    // A new allocation of the shard is not given the old one's failure: it
    // copies for itself.
    let moved = restoring_state_of(
        "b0",
        RecoverySource::Snapshot(Box::new(source("stock"))),
        repository("stock", &fixtures().join("repo")),
    );
    let b = assigned(&moved);
    assert_eq!(b.copy.allocation_id, "b0");
    assert_eq!(w.engine.prepare(&moved, &b), Prepared::Pending);
    assert!(matches!(settle(&w.engine, &moved, &b), Prepared::Failed(_)));
    // Answered once: asked again, it copies again.
    assert_eq!(w.engine.prepare(&moved, &b), Prepared::Pending);
}

#[test]
fn no_copy_starts_past_the_memory_the_running_ones_hold() {
    let w = world(&fixtures());
    let held: Vec<_> = (0..MAX_RUNNING)
        .map(|_| {
            w.engine
                .copier
                .budget
                .try_reserve(oss_mem::Pool::WriteBuffers, COPY_RESERVED)
                .unwrap()
        })
        .collect();
    let s = snapshot_state();
    let a = assigned(&s);
    assert_eq!(w.engine.prepare(&s, &a), Prepared::Pending);
    assert!(w.engine.copier.jobs().is_empty(), "nothing started");
    drop(held);
    assert_eq!(settle(&w.engine, &s, &a), Prepared::Ready);
}

#[test]
fn a_copy_of_a_deleted_index_stops_and_lands_nothing() {
    let w = world_with(&fixtures(), Arc::new(|_: &str| false));
    let s = snapshot_state();
    let a = assigned(&s);
    let Prepared::Failed(why) = settle(&w.engine, &s, &a) else {
        panic!("the copy stops");
    };
    assert!(why.contains("cancel") || why.contains("give up"), "{why}");
    assert!(!manifest(&w, &s));
}

#[test]
fn a_panicking_copy_is_a_failure_not_a_copy_pending_for_ever() {
    let w = world_with(&fixtures(), Arc::new(|_: &str| panic!("planted")));
    let s = snapshot_state();
    let a = assigned(&s);
    assert_eq!(
        settle(&w.engine, &s, &a),
        Prepared::Failed("the copy panicked".to_owned())
    );
}

#[test]
fn only_a_store_error_that_may_pass_is_tried_again() {
    use oss_blob::BlobError;
    use oss_meta::RestoreError;
    let passing = |e: RestoreError| matches!(CopyError::from(e), CopyError::Passing(_));
    for e in [
        BlobError::Throttled,
        BlobError::Unavailable,
        BlobError::Busy,
        BlobError::Unexpected(503),
    ] {
        assert!(passing(RestoreError::Blob(e)));
    }
    for e in [
        BlobError::NotFound,
        BlobError::Unexpected(403),
        BlobError::Denied,
    ] {
        assert!(!passing(RestoreError::Blob(e)));
    }
    assert!(!passing(RestoreError::Conflict { shard: 0 }));
    assert!(!passing(RestoreError::Cancelled));
}

#[test]
fn a_relocation_target_or_another_copy_of_the_shard_is_never_copied() {
    let w = world(&fixtures());
    let s = snapshot_state();
    let a = assigned(&s);
    let mut moving = a.clone();
    moving.relocation_target = true;
    assert_eq!(w.engine.prepare(&s, &moving), Prepared::Ready);
    let mut other = a.clone();
    other.copy.allocation_id = "not-in-the-table".to_owned();
    assert_eq!(w.engine.prepare(&s, &other), Prepared::Ready);
    let mut started = a;
    started.initializing = false;
    assert_eq!(w.engine.prepare(&s, &started), Prepared::Ready);
    assert!(w.engine.copier.jobs().is_empty());
}
