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
    let (store_root, dir) = (
        root.display().to_string(),
        copies.path().display().to_string(),
    );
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
    (start(&seed::node_config(lookup)).expect("boots"), copies)
}

fn cluster(root: &Path, extra: &[(&str, String)]) -> Vec<(Node, TempDir)> {
    bucket(root);
    ["a", "b", "c"]
        .iter()
        .map(|id| boot(root, id, extra))
        .collect()
}

// Asks every node until one answers `request` for real (the leader).
fn ask(nodes: &[(Node, TempDir)], root: &Path, group: u64, request: &Request) -> Reply {
    let until = Instant::now()
        .checked_add(Duration::from_secs(120))
        .unwrap();
    loop {
        for (node, _) in nodes {
            match call_group(node, root, group, request) {
                Some(Reply::NotLeader(_) | Reply::Busy) | None => {}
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
    let sets = FsStore::new(backups.path()).unwrap();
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
        let until = Instant::now().checked_add(Duration::from_secs(90)).unwrap();
        while latest(&sets).is_none() {
            assert!(Instant::now() < until, "no backup set was written");
            std::thread::sleep(Duration::from_millis(200));
        }
        generation
    };
    let set = latest(&sets).unwrap();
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
