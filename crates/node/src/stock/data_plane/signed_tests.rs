//! A member's quorum log replica over its stock transport server: a writer
//! signing with the bucket's secret reaches it under the lease's identity,
//! and a caller with another secret is refused.

// ARITH: test deadlines a few seconds past now.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::lease::{LeaseClock, SystemClock};
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::actions::blob::BLOB_READ_ACTION;
use oss_transport::actions::copy_confirm::COPY_CONFIRM_ACTION;
use oss_transport::actions::quorum_log::INCARNATION_ACTION;
use oss_transport::auth::{AuthConfig, Authenticator, identity};
use oss_transport::client::{Call, Client, ClientConfig, PeerId};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handlers, Server, ServerConfig};
use oss_transport::version::WireVersion;
use oss_writer::log::quorum::{LogPeer, PeerError};

use super::Signed;
use crate::boot::NodeConfig;
use crate::quorum_peer::{PeerProcess, TransportLogPeer};

const NAME: &str = "rust-1";
const EPHEMERAL: &str = "stock-eph";

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

fn copy_dir() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("stock-signed-{}-{n}", std::process::id()));
    // A run killed before its members dropped leaves its directories, and
    // a later process may get the same id: start from an empty one.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A member's configuration, serving ebs with `dir` when given.
fn config(dir: Option<&std::path::Path>) -> NodeConfig {
    let dir = dir.map(|d| d.to_string_lossy().into_owned());
    NodeConfig::from_lookup(|key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(".".into()),
        "OSS_NODE_ID" => Some(NAME.into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
        "OSS_LOCAL_COPY_DIR" => dir.clone(),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".into()),
        "OSS_EBS_COPY_CONFIRM"
        | "serverless.wal.node_log.quorum.replica.enabled"
        | "serverless.wal.node_log.quorum.enabled" => dir.as_ref().map(|_| "true".into()),
        _ => None,
    })
    .unwrap()
}

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: NAME.into(),
        id: "random-stock-id".into(),
        ephemeral_id: EPHEMERAL.into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 0,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// A writer's peer link to the member at `address`, signing with the
/// secret of `store`.
fn writer(store: &Arc<Emulator>, address: std::net::SocketAddr) -> TransportLogPeer {
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let secrets = TransportSecretStore::new(
        Arc::clone(store) as Arc<dyn BlobStore>,
        "",
        Arc::clone(&clock),
    )
    .unwrap();
    let auth = Authenticator::new(
        AuthConfig {
            identity: identity("rust-2", "e2"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(oss_cluster::transport_secret::CachedTransportSecrets::new(
            secrets, 60_000,
        )),
        Arc::new(move || clock.now_millis()),
    );
    let process = PeerProcess {
        node_id: NAME.to_owned(),
        ephemeral_id: EPHEMERAL.to_owned(),
        address,
        zone: None,
    };
    TransportLogPeer::new(
        Arc::new(Client::new(ClientConfig::default(), budget())),
        Arc::new(auth),
        Box::new(move |id: &str| (id == NAME).then(|| process.clone())),
        Duration::from_secs(5),
        budget(),
    )
}

// docs/specs/stock-ebs AC-6
#[test]
fn a_members_replica_answers_signed_writers_and_refuses_others() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = copy_dir();
    let mut handlers = Handlers::new();
    let mut server = ServerConfig::new(node(), "cluster", 8);
    let signed = Signed::add(
        (&mut handlers, &mut server),
        &config(Some(&dir)),
        (&(Arc::clone(&store) as Arc<dyn BlobStore>), EPHEMERAL),
    )
    .unwrap()
    .expect("an ebs member signs");
    let lane = &server.lanes[0];
    assert_eq!(lane.actions, oss_transport::actions::quorum_log::ACTIONS);
    assert_eq!((lane.workers, lane.queue), (4, 8), "bounded on a member");
    // Peer reads (searches' and holders'), then confirmations (single and
    // bulk), each on lanes of their own, as on a serverless node.
    let actions: Vec<&str> = server.lanes[1..]
        .iter()
        .map(|l| l.actions[0].as_str())
        .collect();
    assert_eq!(
        actions,
        [
            BLOB_READ_ACTION,
            BLOB_READ_ACTION,
            COPY_CONFIRM_ACTION,
            COPY_CONFIRM_ACTION
        ]
    );
    assert!(
        server.lanes.iter().all(|l| l.workers <= 4 && l.queue <= 8),
        "{:?}",
        server.lanes
    );
    for action in [BLOB_READ_ACTION, COPY_CONFIRM_ACTION] {
        assert!(handlers.contains_key(action), "{action}");
    }
    let bound = Server::bind("127.0.0.1:0".parse().unwrap(), server, budget(), handlers).unwrap();
    let peer = writer(&store, bound.address());
    // The journal opens on a thread of its own.
    let deadline = Instant::now() + Duration::from_secs(10);
    let incarnation = loop {
        match peer.incarnation(NAME) {
            Ok(id) => break id,
            Err(e) if Instant::now() < deadline => {
                let _ = e;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("the replica never answered: {e:?}"),
        }
    };
    assert!(signed.replica.advertises(), "open, so the lease says so");
    assert_ne!(incarnation, [0; 16]);
    // Another bucket's secret is refused before the replica sees it.
    let stranger = writer(&Arc::new(Emulator::new(1 << 30, 8)), bound.address());
    match stranger.incarnation(NAME) {
        Err(PeerError::Failed(why)) => assert!(why.contains("FORBIDDEN"), "{why}"),
        other => panic!("not refused for its signature: {other:?}"),
    }
    // A caller that signs nothing, as a Java node, is refused the same way.
    let client = Client::new(ClientConfig::default(), budget());
    let peer = PeerId {
        address: bound.address(),
        ephemeral_id: Some(EPHEMERAL.into()),
        zone: None,
    };
    let call = Call {
        action: INCARNATION_ACTION,
        headers: &[],
        compress: false,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let unsigned = client
        .call(&peer, call, |_| Ok(()))
        .map(|_| ())
        .unwrap_err();
    assert!(
        format!("{unsigned:?}").contains("FORBIDDEN"),
        "{unsigned:?}"
    );
    drop(bound);
    drop(signed);
    std::fs::remove_dir_all(dir).ok();
}

// docs/specs/stock-ebs AC-6
#[test]
fn a_member_without_the_quorum_log_adds_nothing() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 30, 7));
    let mut handlers = Handlers::new();
    let mut server = ServerConfig::new(node(), "cluster", 8);
    let none = Signed::add(
        (&mut handlers, &mut server),
        &config(None),
        (&store, EPHEMERAL),
    )
    .unwrap();
    assert!(none.is_none());
    assert!(handlers.is_empty() && server.lanes.is_empty());
}
