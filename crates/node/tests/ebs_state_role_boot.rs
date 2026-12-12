//! docs/specs/ebs-state-role AC-26: a booted node with the state role off
//! does not know its actions; with it on and itself the only voter it
//! elects itself and serves a register write and read over the signed
//! transport, from a directory it keeps beside a marker, and a directory
//! that was emptied after use is refused at start.

#![cfg(all(feature = "reader", feature = "writer"))]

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
use oss_transport::actions::state::{CALL_ACTION, StateFrame};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, Client, ClientConfig, PeerId};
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
        _ => None,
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
