//! docs/specs/ebs-state-role AC-26: a booted node with the state role off
//! does not know its actions; with it on and itself the only voter it
//! elects itself and serves a register write and read over the signed
//! transport, from a directory it keeps beside a marker, and a directory
//! that was emptied after use is refused at start.

#![cfg(all(feature = "reader", feature = "writer"))]

#[path = "server/rustfs_rig.rs"]
mod rustfs_rig;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::{Node, NodeConfig, start};
use oss_state::command::{Op, Query, Reply};
use oss_state::wire::{Request, decode_reply, encode_request};
use oss_testkit::TempDir;
use oss_transport::actions::state::{CALL_ACTION, REPLICA_ACTION, StateFrame};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::stream::{Input, Output};

struct Fixed(Arc<Secrets>);

impl SecretSource for Fixed {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::clone(&self.0))
    }

    fn refresh(&self) {}
}

fn now_millis() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn node(root: &Path, copies: &Path, on: bool) -> Result<Node, oss_node::boot::BootError> {
    node_with(root, copies, on, &[])
}

fn node_with(
    root: &Path,
    copies: &Path,
    on: bool,
    extra: &[(&str, String)],
) -> Result<Node, oss_node::boot::BootError> {
    // The host's own disk may be past stock's marks; placement by disk
    // class has tests of its own.
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[(
                "cluster.routing.allocation.disk.threshold_enabled",
                Some("false"),
            )],
            &mut buf,
        )
        .unwrap();
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "serverless.state.enabled" if on => Some("true".to_owned()),
        "serverless.state.voters" if on => Some("1=n1".to_owned()),
        other => extra
            .iter()
            .find(|(k, _)| *k == other)
            .map(|(_, v)| v.clone()),
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid"))
}

/// Sends `request` to `node`, signed with the cluster's transport secret;
/// `None` when the action is unknown or not ready yet.
fn call(node: &Node, root: &Path, request: &Request) -> Option<Reply> {
    call_group(node, root, 1, request)
}

fn call_group(node: &Node, root: &Path, group: u64, request: &Request) -> Option<Reply> {
    let store = Arc::new(FsStore::new(root).unwrap());
    let secrets = TransportSecretStore::new(store, "", Arc::new(SystemClock))
        .unwrap()
        .read()
        .unwrap();
    let auth = Authenticator::new(
        AuthConfig {
            identity: identity("tester", "e1"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Fixed(Arc::new(secrets))),
        Arc::new(now_millis),
    );
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .unwrap(),
    );
    let client = Client::new(ClientConfig::default(), budget);
    let mut body = Vec::new();
    encode_request(request, &mut body);
    let frame = StateFrame {
        group,
        body,
        ..StateFrame::default()
    };
    let mut message = Vec::new();
    frame
        .write(&mut Output::new(&mut message, 1 << 20))
        .unwrap();
    let mac = auth
        .sign(CALL_ACTION, &message, &node.transport_identity(), &[])
        .unwrap();
    let headers = [(MAC_HEADER.to_owned(), mac)];
    let peer = PeerId {
        address: node.transport_addr(),
        ephemeral_id: Some(node.ephemeral_id().to_owned()),
        zone: None,
    };
    let call = Call {
        action: CALL_ACTION,
        headers: &headers,
        compress: false,
        deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
    };
    let answer = client.call(&peer, call, |out| out.bytes(&message)).ok()?;
    let frame = StateFrame::read(&mut Input::new(answer.message())).ok()?;
    decode_reply(&frame.body)
}

/// Asks until the group has a leader and answers `request` for real.
fn settled_group(node: &Node, root: &Path, group: u64, request: &Request) -> Reply {
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    loop {
        match call_group(node, root, group, request) {
            Some(Reply::NotLeader(_) | Reply::Busy) | None if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Some(reply) => return reply,
            None => panic!("no answer"),
        }
    }
}

#[test]
fn off_by_default_the_actions_are_unknown() {
    let (root, copies) = (TempDir::new("state-off"), TempDir::new("state-off-c"));
    let node = node(root.path(), copies.path(), false).expect("boots");
    assert!(
        call(
            &node,
            root.path(),
            &Request::Query(Query::Get { key: "k".into() })
        )
        .is_none()
    );
}

#[test]
fn a_one_voter_group_serves_writes_and_reads_and_an_emptied_directory_is_refused() {
    let (root, copies) = (TempDir::new("state-on"), TempDir::new("state-on-c"));
    {
        let node = node(root.path(), copies.path(), true).expect("boots");
        let put = Request::Op(Op::Create {
            key: "k".into(),
            value: b"v".to_vec(),
            rand: 7,
        });
        assert!(matches!(
            settled_group(&node, root.path(), 2, &put),
            Reply::Swap(_)
        ));
        // The root takes the range map only.
        assert!(call(&node, root.path(), &put).is_none());
        let get = Request::Query(Query::Get { key: "k".into() });
        match settled_group(&node, root.path(), 2, &get) {
            Reply::Value(Some((_, v))) => assert_eq!(v, b"v"),
            other => panic!("{other:?}"),
        }
    }
    // Same directory again: the replica comes back with its register.
    {
        let node = node(root.path(), copies.path(), true).expect("boots again");
        let get = Request::Query(Query::Get { key: "k".into() });
        assert!(matches!(
            settled_group(&node, root.path(), 2, &get),
            Reply::Value(Some(_))
        ));
    }
    std::fs::remove_dir_all(copies.path().join("state")).unwrap();
    assert!(node(root.path(), copies.path(), true).is_err());
}

#[test]
fn a_voter_boots_the_root_and_the_first_range_and_a_wiped_range_is_refused() {
    let (root, copies) = (TempDir::new("state-two"), TempDir::new("state-two-c"));
    let put = Request::Op(Op::Create {
        key: "k".into(),
        value: b"v".to_vec(),
        rand: 7,
    });
    let get = Request::Query(Query::Get { key: "k".into() });
    {
        let node = node(root.path(), copies.path(), true).expect("boots");
        assert!(matches!(
            settled_group(&node, root.path(), 2, &put),
            Reply::Swap(_)
        ));
        // The root and the range are two groups: the key is only in one.
        assert!(matches!(
            settled_group(&node, root.path(), 1, &get),
            Reply::Value(None)
        ));
    }
    {
        let node = node(root.path(), copies.path(), true).expect("boots again");
        assert!(matches!(
            settled_group(&node, root.path(), 2, &get),
            Reply::Value(Some(_))
        ));
    }
    // The range's directory is gone while the node has run before: refused.
    let dir = copies.path().join("state-g2");
    std::fs::remove_dir_all(&dir).unwrap();
    let err = node(root.path(), copies.path(), true)
        .err()
        .expect("refused");
    assert!(err.to_string().contains("has no replica here"), "{err}");
    // An earlier layout ran here without the range: also refused, never
    // started empty.
    std::fs::remove_file(copies.path().join("state-g2.opened")).unwrap();
    let err = node(root.path(), copies.path(), true)
        .err()
        .expect("refused");
    assert!(err.to_string().contains("has no replica here"), "{err}");
}

fn latest_set(store: &dyn oss_blob::BlobStore, key: &str) -> Option<u64> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    let mut sink = |c: &[u8]| {
        out.extend_from_slice(c);
        Ok(())
    };
    store
        .get(key, oss_blob::ByteRange::Full, &mut buf, &mut sink)
        .ok()?;
    std::str::from_utf8(&out).ok()?.trim().parse().ok()
}

// docs/specs/ebs-state-role AC-50: a voter backs its groups up; its volume
// and the cluster's bucket are lost; a new voter restores the set at its
// first boot and serves the registers, ahead of every generation the lost
// one handed out; booted again, it keeps them and ignores the setting.
#[test]
fn a_backup_set_restores_every_group_into_a_new_voter_ahead_of_the_lost_one() {
    let backups = TempDir::new("state-bk-store");
    let location = backups.path().display().to_string();
    let store = [
        ("serverless.state.backup.store", "fs".to_owned()),
        ("serverless.state.backup.fs.location", location),
    ];
    let latest = || latest_set(&FsStore::new(backups.path()).unwrap(), "latest");
    back_up_and_restore(&store, &latest);
}

// The same over S3 on a RustFS process: the twin of the test above.
#[test]
#[ignore = "twin: run by hand with RUSTFS_BIN"]
fn a_backup_set_on_rustfs_restores_into_a_new_voter() {
    let Some((_server, endpoint)) = rustfs_rig::start("state-backup") else {
        eprintln!("skipped: RUSTFS_BIN is not set");
        return;
    };
    let store = [
        ("serverless.state.backup.store", "s3".to_owned()),
        ("serverless.state.backup.s3.endpoint", endpoint.clone()),
        (
            "serverless.state.backup.s3.bucket",
            "state-backup".to_owned(),
        ),
        (
            "serverless.state.backup.s3.base_path",
            "cluster-a".to_owned(),
        ),
        (
            "OSS_STATE_BACKUP_S3_ACCESS_KEY",
            rustfs_rig::RUSTFS_ACCESS.to_owned(),
        ),
        (
            "OSS_STATE_BACKUP_S3_SECRET_KEY",
            rustfs_rig::RUSTFS_SECRET.to_owned(),
        ),
    ];
    let s3 = oss_blob::S3Store::new(oss_blob::S3Config::new(
        &endpoint,
        "state-backup",
        "us-east-1",
        oss_blob::Credentials::new(rustfs_rig::RUSTFS_ACCESS, rustfs_rig::RUSTFS_SECRET),
    ))
    .unwrap();
    let latest = || latest_set(&s3, "cluster-a/latest");
    back_up_and_restore(&store, &latest);
}

fn back_up_and_restore(store: &[(&'static str, String)], latest: &dyn Fn() -> Option<u64>) {
    let (root, copies) = (TempDir::new("state-bk"), TempDir::new("state-bk-c"));
    let mut backing = store.to_vec();
    backing.push(("serverless.state.backup.enabled", "true".to_owned()));
    backing.push((
        "serverless.state.backup.interval_millis",
        "10000".to_owned(),
    ));
    let put = Request::Op(Op::Create {
        key: "k".into(),
        value: b"v".to_vec(),
        rand: 7,
    });
    let get = Request::Query(Query::Get { key: "k".into() });
    let before = {
        let node = node_with(root.path(), copies.path(), true, &backing).expect("boots");
        assert!(matches!(
            settled_group(&node, root.path(), 2, &put),
            Reply::Swap(_)
        ));
        let Reply::Value(Some((generation, _))) = settled_group(&node, root.path(), 2, &get) else {
            panic!("no register");
        };
        let until = Instant::now().checked_add(Duration::from_secs(60)).unwrap();
        while latest().is_none() {
            assert!(Instant::now() < until, "no backup set was written");
            std::thread::sleep(Duration::from_millis(200));
        }
        generation
    };
    let set = latest().unwrap();
    // The voter's volume and the cluster's bucket are gone.
    let (root2, copies2) = (TempDir::new("state-bk2"), TempDir::new("state-bk2-c"));
    let mut restoring = store.to_vec();
    restoring.push(("serverless.state.backup.restore_set", set.to_string()));
    for round in 0..2 {
        let node = node_with(root2.path(), copies2.path(), true, &restoring).expect("boots");
        match settled_group(&node, root2.path(), 2, &get) {
            Reply::Value(Some((generation, v))) => {
                assert_eq!(v, b"v", "round {round}");
                assert_eq!(generation, before.saturating_add(1 << 40), "round {round}");
            }
            other => panic!("round {round}: {other:?}"),
        }
        // The root came back too, and serves.
        let map = Request::Query(Query::Get {
            key: "ranges/".into(),
        });
        assert!(matches!(
            settled_group(&node, root2.path(), 1, &map),
            Reply::Value(_)
        ));
    }
    // A set that does not exist fails the boot of an empty voter.
    let (root3, copies3) = (TempDir::new("state-bk3"), TempDir::new("state-bk3-c"));
    let mut missing = store.to_vec();
    missing.push((
        "serverless.state.backup.restore_set",
        set.saturating_add(100).to_string(),
    ));
    let err = node_with(root3.path(), copies3.path(), true, &missing)
        .err()
        .expect("refused");
    assert!(err.to_string().contains("does not exist"), "{err}");
}

/// The message of a refusal, or `None` for an answer.
fn refusal(result: Result<oss_transport::client::Answer, CallError>) -> Option<String> {
    match result {
        Ok(_) => None,
        Err(CallError::Unauthorized(e) | CallError::Remote(e)) => {
            Some(e.root().message.clone().unwrap_or_default())
        }
        Err(other) => Some(format!("{other:?}")),
    }
}

#[test]
fn a_resent_replica_message_is_not_refused_as_a_replay_and_a_resent_call_is() {
    let (root, copies) = (TempDir::new("state-replay"), TempDir::new("state-replay-c"));
    let node = node(root.path(), copies.path(), true).expect("boots");
    let store = Arc::new(FsStore::new(root.path()).unwrap());
    let secrets = TransportSecretStore::new(store, "", Arc::new(SystemClock))
        .unwrap()
        .read()
        .unwrap();
    let auth = Authenticator::new(
        AuthConfig {
            identity: identity("tester", "e1"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Fixed(Arc::new(secrets))),
        Arc::new(now_millis),
    );
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .unwrap(),
    );
    let client = Client::new(ClientConfig::default(), budget);
    let peer = PeerId {
        address: node.transport_addr(),
        ephemeral_id: Some(node.ephemeral_id().to_owned()),
        zone: None,
    };
    let mut message = Vec::new();
    StateFrame {
        group: 1,
        body: vec![0],
        ..StateFrame::default()
    }
    .write(&mut Output::new(&mut message, 1 << 20))
    .unwrap();
    let twice = |action: &'static str| {
        let mac = auth
            .sign(action, &message, &node.transport_identity(), &[])
            .unwrap();
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let send = || {
            let call = Call {
                action,
                headers: &headers,
                compress: false,
                deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
            };
            refusal(client.call(&peer, call, |out| out.bytes(&message)))
        };
        (send(), send())
    };
    let replay = |m: &Option<String>| m.as_deref().is_some_and(|m| m.contains("replayed"));
    // The replica action refuses a sender outside the group the same way
    // both times, never as a replay.
    let (first, second) = twice(REPLICA_ACTION);
    assert!(!replay(&first) && !replay(&second), "{first:?} {second:?}");
    assert_eq!(first, second);
    // The call action takes a signed request once.
    let (first, second) = twice(CALL_ACTION);
    assert!(!replay(&first), "{first:?}");
    assert!(replay(&second), "{second:?}");
}
