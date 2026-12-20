//! docs/specs/ebs-state-role AC-50: three booted voters back their groups
//! up to an fs store; every volume and the bucket are lost; three new
//! voters restore the same set at their first boot, elect, serve the
//! registers ahead of every generation the lost cluster handed out, and
//! take new writes.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/state_call.rs"]
mod state_call;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, ByteRange, FsStore};
use oss_node::boot::{Node, start};
use oss_state::command::{Op, Query, Reply};
use oss_state::disk::Disk as _;
use oss_state::fsdisk::FsDisk;
use oss_state::wire::Request;
use oss_testkit as _;
use oss_testkit::TempDir;

use state_call::call_group;

const VOTERS: &str = "1=a,2=b,3=c";

fn bucket(root: &Path) {
    let store = FsStore::new(root).unwrap();
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::new(store), "")
        .unwrap()
        .update(
            &[(
                "cluster.routing.allocation.disk.threshold_enabled",
                Some("false"),
            )],
            &mut buf,
        )
        .unwrap();
}

fn boot(root: &Path, id: &str, extra: &[(&str, String)]) -> (Node, TempDir) {
    let copies = TempDir::new(&format!("state-backup-{id}"));
    (boot_in(root, id, copies.path(), extra), copies)
}

fn boot_in(root: &Path, id: &str, copies: &Path, extra: &[(&str, String)]) -> Node {
    let (store_root, dir) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(store_root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(dir.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "serverless.state.enabled" => Some("true".to_owned()),
        "serverless.state.voters" => Some(VOTERS.to_owned()),
        other => extra
            .iter()
            .find(|(k, _)| *k == other)
            .map(|(_, v)| v.clone()),
    };
    start(&seed::node_config(lookup)).expect("boots")
}

fn cluster(root: &Path, extra: &[(&str, String)]) -> Vec<(Node, TempDir)> {
    bucket(root);
    ["a", "b", "c"]
        .iter()
        .map(|id| boot(root, id, extra))
        .collect()
}

// Asks every node until one answers `request` for real (the leader). An
// ambiguous write (its leader stepped down before it knew the outcome) is
// asked again: a create that did apply then answers as a swap that lost.
fn ask(nodes: &[(Node, TempDir)], root: &Path, group: u64, request: &Request) -> Reply {
    let until = Instant::now()
        .checked_add(Duration::from_secs(120))
        .unwrap();
    loop {
        for (node, _) in nodes {
            match call_group(node, root, group, request) {
                Some(Reply::NotLeader(_) | Reply::Busy | Reply::Ambiguous) | None => {}
                Some(reply) => return reply,
            }
        }
        assert!(Instant::now() < until, "group {group} never answered");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn latest(store: &FsStore) -> Option<u64> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    let mut sink = |c: &[u8]| {
        out.extend_from_slice(c);
        Ok(())
    };
    store
        .get("latest", ByteRange::Full, &mut buf, &mut sink)
        .ok()?;
    std::str::from_utf8(&out).ok()?.trim().parse().ok()
}

// Whether the latest set holds register `key` in group 2. A round that
// exported before a write and wrote its set after holds a set without it,
// so a test waits for the set it restores to hold what it checks.
fn latest_holding(backups: &Path, key: &str) -> Option<u64> {
    let sets = FsStore::new(backups).ok()?;
    let seq = latest(&sets)?;
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(backups).ok()?);
    let manifest = oss_node::state_role::BackupTarget::new(store, "")
        .set(seq)
        .ok()??;
    let entry = manifest.groups.iter().find(|e| e.group == 2)?;
    let mut bytes = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut sink = |c: &[u8]| {
        bytes.extend_from_slice(c);
        Ok(())
    };
    sets.get(&entry.key, ByteRange::Full, &mut buf, &mut sink)
        .ok()?;
    let scratch = TempDir::new("state-backup-peek");
    let disk = FsDisk::open(scratch.path()).ok()?;
    let file = disk.open("g2", true).ok()?;
    file.append(&bytes).ok()?;
    let max = oss_state::Config::default().max_bytes;
    let loaded = oss_state::snapshot::load_file(file.as_ref(), max, 0)?;
    loaded.kv.iter().any(|(k, _, _)| k == key).then_some(seq)
}

// Waits for a set that holds `key` in group 2.
fn wait_for_set_holding(backups: &Path, key: &str) -> u64 {
    let until = Instant::now().checked_add(Duration::from_secs(90)).unwrap();
    loop {
        if let Some(seq) = latest_holding(backups, key) {
            return seq;
        }
        assert!(Instant::now() < until, "no backup set holds {key}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn create(key: &str, rand: u64) -> Request {
    Request::Op(Op::Create {
        key: key.into(),
        value: b"v".to_vec(),
        rand,
    })
}

fn get(key: &str) -> Request {
    Request::Query(Query::Get { key: key.into() })
}

#[test]
fn three_new_voters_restore_one_set_elect_and_serve_ahead_of_the_lost_cluster() {
    let backups = TempDir::new("state-backup-store");
    let target = [
        ("serverless.state.backup.store", "fs".to_owned()),
        (
            "serverless.state.backup.fs.location",
            backups.path().display().to_string(),
        ),
    ];
    let mut backing = target.to_vec();
    backing.push(("serverless.state.backup.enabled", "true".to_owned()));
    backing.push((
        "serverless.state.backup.interval_millis",
        "10000".to_owned(),
    ));
    let root = TempDir::new("state-backup-bucket");
    let before = {
        let nodes = cluster(root.path(), &backing);
        assert!(matches!(
            ask(&nodes, root.path(), 2, &create("k", 7)),
            Reply::Swap(_)
        ));
        let Reply::Value(Some((generation, _))) = ask(&nodes, root.path(), 2, &get("k")) else {
            panic!("no register");
        };
        (generation, wait_for_set_holding(backups.path(), "k"))
    };
    let (before, set) = before;
    // Every volume and the bucket are gone; three new voters restore.
    let root2 = TempDir::new("state-backup-bucket2");
    let mut restoring = target.to_vec();
    restoring.push(("serverless.state.backup.restore_set", set.to_string()));
    let nodes = cluster(root2.path(), &restoring);
    match ask(&nodes, root2.path(), 2, &get("k")) {
        Reply::Value(Some((generation, v))) => {
            assert_eq!(v, b"v");
            assert_eq!(generation, before.saturating_add(1 << 40));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        ask(&nodes, root2.path(), 1, &get("ranges/")),
        Reply::Value(_)
    ));
    // The restored group takes a new write and replicates it to a quorum.
    assert!(matches!(
        ask(&nodes, root2.path(), 2, &create("after", 9)),
        Reply::Swap(_)
    ));
    assert!(matches!(
        ask(&nodes, root2.path(), 2, &get("after")),
        Reply::Value(Some(_))
    ));
}

// docs/specs/ebs-state-role AC-50: a majority of voter volumes is lost and
// one old voter survives with a volume that holds writes made after the
// set. The two replaced voters restore the set; the survivor boots on its
// old volume, follows them, and its later writes are rolled back with the
// rest; with one restored voter down, the survivor and the other one still
// form a quorum on the restored log.
#[test]
fn an_old_voter_that_survived_follows_the_restored_ones_and_loses_its_later_writes() {
    let backups = TempDir::new("state-backup-store-old");
    let target = [
        ("serverless.state.backup.store", "fs".to_owned()),
        (
            "serverless.state.backup.fs.location",
            backups.path().display().to_string(),
        ),
    ];
    let mut backing = target.to_vec();
    backing.push(("serverless.state.backup.enabled", "true".to_owned()));
    backing.push((
        "serverless.state.backup.interval_millis",
        "10000".to_owned(),
    ));
    let root = TempDir::new("state-backup-bucket-old");
    bucket(root.path());
    let kept: Vec<TempDir> = ["a", "b", "c"]
        .iter()
        .map(|id| TempDir::new(&format!("state-backup-old-{id}")))
        .collect();
    let old = |extra: &[(&str, String)]| -> Vec<(Node, TempDir)> {
        ["a", "b", "c"]
            .iter()
            .zip(&kept)
            .map(|(id, dir)| {
                let node = boot_in(root.path(), id, dir.path(), extra);
                (node, TempDir::new("state-backup-unused"))
            })
            .collect()
    };
    let (before, set) = {
        let nodes = old(&backing);
        assert!(matches!(
            ask(&nodes, root.path(), 2, &create("k", 7)),
            Reply::Swap(_)
        ));
        let Reply::Value(Some((generation, _))) = ask(&nodes, root.path(), 2, &get("k")) else {
            panic!("no register");
        };
        (generation, wait_for_set_holding(backups.path(), "k"))
    };
    {
        // The old cluster restarts (a new term, past the set's) and writes
        // once more, on every voter, the survivor included.
        let nodes = old(&[]);
        assert!(matches!(
            ask(&nodes, root.path(), 2, &create("late", 8)),
            Reply::Swap(_)
        ));
    }
    // b and c lost their volumes and restore; a keeps its own.
    let mut restoring = target.to_vec();
    restoring.push(("serverless.state.backup.restore_set", set.to_string()));
    let b = boot(root.path(), "b", &restoring);
    let c = boot(root.path(), "c", &restoring);
    let a = boot_in(root.path(), "a", kept[0].path(), &[]);
    let mut nodes = vec![b, c, (a, TempDir::new("state-backup-a-unused2"))];
    match ask(&nodes, root.path(), 2, &get("k")) {
        Reply::Value(Some((generation, _))) => {
            assert_eq!(generation, before.saturating_add(1 << 40));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        ask(&nodes, root.path(), 2, &get("late")),
        Reply::Value(None)
    ));
    assert!(matches!(
        ask(&nodes, root.path(), 2, &create("after", 9)),
        Reply::Swap(_)
    ));
    // One restored voter down: the survivor and the other form a quorum,
    // so the survivor holds the restored log, not its own.
    drop(nodes.remove(0));
    assert!(matches!(
        ask(&nodes, root.path(), 2, &create("with-survivor", 10)),
        Reply::Swap(_)
    ));
    assert!(matches!(
        ask(&nodes, root.path(), 2, &get("late")),
        Reply::Value(None)
    ));
    match ask(&nodes, root.path(), 2, &get("k")) {
        Reply::Value(Some((generation, _))) => {
            assert_eq!(generation, before.saturating_add(1 << 40));
        }
        other => panic!("{other:?}"),
    }
}

// The marker is one short line.
#[allow(clippy::disallowed_methods)]
fn marker_set(state: &Path) -> String {
    std::fs::read_to_string(oss_node::state_role::restored_marker(state))
        .unwrap()
        .trim()
        .to_owned()
}

// docs/specs/ebs-state-role AC-50: a voter whose boot stopped in the middle
// of a restore. One stopped after seeding every group of an older set but
// before its restore marker, with a download left in its scratch directory:
// its next boot clears all of it and restores the set it is told. One
// stopped after its restore marker but before its boot marker: its next
// boot keeps what it restored (its replicas may have voted) and ignores
// the setting. With a third, fresh voter they elect and serve the set.
#[test]
fn a_boot_that_stopped_inside_a_restore_is_redone_before_its_marker_and_kept_after() {
    let backups = TempDir::new("state-backup-store-crash");
    let target = [
        ("serverless.state.backup.store", "fs".to_owned()),
        (
            "serverless.state.backup.fs.location",
            backups.path().display().to_string(),
        ),
    ];
    let mut backing = target.to_vec();
    backing.push(("serverless.state.backup.enabled", "true".to_owned()));
    backing.push((
        "serverless.state.backup.interval_millis",
        "10000".to_owned(),
    ));
    let root = TempDir::new("state-backup-bucket-crash");
    let (first, second) = {
        let nodes = cluster(root.path(), &backing);
        assert!(matches!(
            ask(&nodes, root.path(), 2, &create("k", 7)),
            Reply::Swap(_)
        ));
        let first = wait_for_set_holding(backups.path(), "k");
        assert!(matches!(
            ask(&nodes, root.path(), 2, &create("k2", 8)),
            Reply::Swap(_)
        ));
        (first, wait_for_set_holding(backups.path(), "k2"))
    };
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(backups.path()).unwrap());
    let from = oss_node::state_role::BackupTarget::new(store, "");
    let dirs: Vec<TempDir> = ["a", "b", "c"]
        .iter()
        .map(|id| TempDir::new(&format!("state-backup-crash-{id}")))
        .collect();
    let state = |i: usize| dirs[i].path().join("state");
    let max = oss_state::Config::default().max_bytes;
    // a: every group of the first set seeded, no restore marker, a
    // download left behind.
    oss_node::state_role::restore(&from, first, &state(0), 1, &[1, 2, 3], max).unwrap();
    std::fs::remove_file(oss_node::state_role::restored_marker(&state(0))).unwrap();
    let scratch = dirs[0].path().join("state.restore");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("g2"), b"half a download").unwrap();
    // b: the first set restored, marker written, never booted.
    oss_node::state_role::restore(&from, first, &state(1), 2, &[1, 2, 3], max).unwrap();
    let root2 = TempDir::new("state-backup-bucket-crash2");
    bucket(root2.path());
    let mut restoring = target.to_vec();
    restoring.push(("serverless.state.backup.restore_set", second.to_string()));
    let nodes: Vec<(Node, TempDir)> = ["a", "b", "c"]
        .iter()
        .zip(&dirs)
        .map(|(id, dir)| {
            let node = boot_in(root2.path(), id, dir.path(), &restoring);
            (node, TempDir::new("state-backup-unused"))
        })
        .collect();
    assert_eq!(marker_set(&state(0)), format!("set {second}"), "redone");
    assert!(!scratch.exists());
    assert_eq!(marker_set(&state(1)), format!("set {first}"), "kept");
    assert_eq!(marker_set(&state(2)), format!("set {second}"));
    match ask(&nodes, root2.path(), 2, &get("k2")) {
        Reply::Value(Some((generation, v))) => {
            assert_eq!(v, b"v");
            assert!(generation > 1 << 40);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        ask(&nodes, root2.path(), 2, &create("after", 9)),
        Reply::Swap(_)
    ));
}
