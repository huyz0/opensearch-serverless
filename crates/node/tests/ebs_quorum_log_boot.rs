//! docs/specs/ebs-quorum-log AC-11, AC-14: a booted node answers the
//! quorum log replica's actions over signed transport calls once its
//! journal opens, `Off` with the setting off or without a local copy
//! directory; a restart keeps the seal floor and the incarnation; node
//! stats show the replica's counts.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;
use oss_transport::actions::quorum_log::{
    APPEND_ACTION, INCARNATION_ACTION, IncarnationRequest, IncarnationResponse, LogFailure,
    LogReadEnd, LogReadRequest, LogReadResponse, READ_ACTION, RECOVER_ACTION, RunRequest,
    RunResponse, SEAL_ACTION, SealRequest, SealResponse,
};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::error::WireError;
use oss_transport::stream::{Input, Output, TaskId};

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

/// Turns the replica on, or not, in the register every node reads at start.
fn seed(root: &Path, enabled: &str) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some(enabled),
                ),
                ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
            ],
            &mut buf,
        )
        .unwrap();
}

fn node(root: &Path, copies: Option<&Path>) -> Node {
    let root = root.display().to_string();
    let copies = copies.map(|c| c.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => return copies.clone(),
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

struct Caller {
    auth: Option<Authenticator>,
    client: Client,
}

fn caller(root: &Path, signed: bool) -> Caller {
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
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 64 << 20)
            .unwrap(),
    );
    Caller {
        auth: signed.then_some(auth),
        client: Client::new(ClientConfig::default(), budget),
    }
}

impl Caller {
    fn call(
        &self,
        node: &Node,
        action: &str,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    ) -> Result<Vec<u8>, CallError> {
        let mut message = Vec::new();
        write(&mut Output::new(&mut message, 1 << 20)).unwrap();
        // ALLOC: one header, in a test.
        let headers: Vec<(String, String)> = self
            .auth
            .as_ref()
            .map(|auth| {
                let mac = auth
                    .sign(action, &message, &node.transport_identity(), &[])
                    .unwrap();
                vec![(MAC_HEADER.to_owned(), mac)]
            })
            .unwrap_or_default();
        let peer = PeerId {
            address: node.transport_addr(),
            ephemeral_id: Some(node.ephemeral_id().to_owned()),
        };
        let call = Call {
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
        };
        self.client
            .call(&peer, call, |out| out.bytes(&message))
            .map(|answer| answer.message().to_vec())
    }

    fn incarnation(&self, node: &Node) -> IncarnationResponse {
        let reply = self
            .call(node, INCARNATION_ACTION, |o| {
                IncarnationRequest::default().write(o)
            })
            .unwrap();
        IncarnationResponse::read(&mut Input::new(&reply)).unwrap()
    }

    /// The incarnation once the journal is open (`Starting` until then).
    fn opened(&self, node: &Node) -> [u8; 16] {
        let until = Instant::now().checked_add(Duration::from_secs(20)).unwrap();
        loop {
            match self.incarnation(node).0 {
                Ok(id) => return id,
                Err(LogFailure::Starting) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => panic!("{other:?}"),
            }
        }
    }

    fn append(
        &self,
        node: &Node,
        id: [u8; 16],
        epoch: u64,
        first: u64,
        frames: Vec<&[u8]>,
    ) -> RunResponse {
        let ask = RunRequest {
            parent: TaskId::EMPTY,
            writer: "w".to_owned(),
            epoch,
            incarnation: id,
            start: 0,
            first,
            lac: first.checked_sub(1),
            trim: 0,
            frames,
        };
        let reply = self.call(node, APPEND_ACTION, |o| ask.write(o)).unwrap();
        RunResponse::read(&mut Input::new(&reply)).unwrap()
    }

    fn seal(&self, node: &Node, epoch: u64) -> SealResponse {
        let ask = SealRequest {
            parent: TaskId::EMPTY,
            writer: "w".to_owned(),
            epoch,
        };
        let reply = self.call(node, SEAL_ACTION, |o| ask.write(o)).unwrap();
        SealResponse::read(&mut Input::new(&reply)).unwrap()
    }
}

#[test]
fn off_or_without_a_local_copy_directory_every_action_answers_off() {
    let dir = TempDir::new("quorum-boot-off");
    let root = dir.path().join("store");
    seed(&root, "false");
    let off = node(&root, Some(&dir.path().join("copies")));
    let caller = caller(&root, true);
    assert_eq!(caller.incarnation(&off).0, Err(LogFailure::Off));
    assert_eq!(
        caller.append(&off, [0; 16], 1, 0, vec![b"x"]).failure,
        Some(LogFailure::Off)
    );
    assert_eq!(caller.seal(&off, 1).0, Err(LogFailure::Off));
    let stats = support::request(
        off.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_quorum_log",
        None,
    );
    assert!(
        !stats.text().contains("serverless_quorum_log"),
        "{}",
        stats.text()
    );
    drop(off);
    seed(&root, "true");
    let no_dir = node(&root, None);
    assert_eq!(caller.incarnation(&no_dir).0, Err(LogFailure::Off));
}

#[test]
fn on_a_booted_replica_answers_keeps_its_floor_and_incarnation_and_shows_its_stats() {
    let dir = TempDir::new("quorum-boot-on");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    seed(&root, "true");
    let caller = caller(&root, true);
    let first = node(&root, Some(&copies));
    let id = caller.opened(&first);
    // An unsigned call is refused.
    let unsigned = self::caller(&root, false);
    assert!(
        unsigned
            .call(&first, INCARNATION_ACTION, |o| IncarnationRequest::default(
            )
            .write(o))
            .is_err()
    );
    let appended = caller.append(&first, id, 1, 0, vec![b"zero", b"one", b"two"]);
    assert_eq!(appended.through, Some(2));
    let gap = caller.append(&first, id, 1, 5, vec![b"five"]);
    assert_eq!(gap.failure, Some(LogFailure::Gap { last: Some(2) }));
    // A run stopped partway by a mismatch keeps its accepted prefix.
    let partial = caller.append(&first, id, 1, 1, vec![b"one", b"TWO", b"three"]);
    assert_eq!(
        (partial.through, partial.failure),
        (Some(1), Some(LogFailure::Mismatch))
    );
    let SealResponse(Ok(sealed)) = caller.seal(&first, 1) else {
        panic!("seal refused");
    };
    assert_eq!(
        (sealed.last, sealed.start, sealed.incarnation),
        (Some(2), Some(0), id)
    );
    // A successor recovers the next entry into the sealed epoch.
    let ask = RunRequest {
        parent: TaskId::EMPTY,
        writer: "w".to_owned(),
        epoch: 1,
        incarnation: id,
        start: 0,
        first: 3,
        lac: None,
        trim: 0,
        frames: vec![b"three"],
    };
    let reply = caller
        .call(&first, RECOVER_ACTION, |o| ask.write(o))
        .unwrap();
    let recovered = RunResponse::read(&mut Input::new(&reply)).unwrap();
    assert_eq!((recovered.through, recovered.failure), (Some(3), None));
    let read = LogReadRequest {
        parent: TaskId::EMPTY,
        writer: "w".to_owned(),
        epoch: 1,
        incarnation: Some(id),
        from: 0,
        to: 3,
        max_bytes: 1 << 20,
    };
    let reply = caller.call(&first, READ_ACTION, |o| read.write(o)).unwrap();
    let LogReadResponse(Ok(entries)) = LogReadResponse::read(&mut Input::new(&reply)).unwrap()
    else {
        panic!("read refused");
    };
    assert_eq!(
        entries.entries,
        vec![
            (0, &b"zero"[..]),
            (1, &b"one"[..]),
            (2, &b"two"[..]),
            (3, &b"three"[..])
        ]
    );
    assert_eq!(entries.end, LogReadEnd::Done);
    let stats = support::request(
        first.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_quorum_log",
        None,
    );
    for part in [
        "\"serverless_quorum_log\":{\"state\":\"open\"",
        "\"append\":{\"ok\":1,\"gap\":1,\"mismatch\":1}",
        "\"recover\":{\"ok\":1}",
        "\"seal\":{\"ok\":1}",
        "\"read\":{\"ok\":1}",
        "\"entries\":4",
    ] {
        assert!(stats.text().contains(part), "{part} in {}", stats.text());
    }
    // A restart keeps the floor and the incarnation: the zombie append is
    // fenced.
    drop(first);
    let second = node(&root, Some(&copies));
    assert_eq!(caller.opened(&second), id);
    let zombie = caller.append(&second, id, 1, 3, vec![b"three"]);
    assert!(
        matches!(zombie.failure, Some(LogFailure::Fenced { .. })),
        "{zombie:?}"
    );
}

/// The writer's transport client for the quorum log, over the signed
/// caller's secrets, to `node` by its id.
fn log_peer(root: &Path, node: &Node) -> oss_node::quorum_peer::TransportLogPeer {
    let caller = caller(root, true);
    let process = oss_node::quorum_peer::PeerProcess {
        node_id: "n1".to_owned(),
        ephemeral_id: node.ephemeral_id().to_owned(),
        address: node.transport_addr(),
    };
    oss_node::quorum_peer::TransportLogPeer::new(
        Arc::new(caller.client),
        Arc::new(caller.auth.unwrap()),
        Box::new(move |id: &str| (id == "n1").then(|| process.clone())),
        Duration::from_secs(10),
        budget(),
    )
}

#[test]
fn the_writers_transport_peer_appends_and_reads_refusals_off_and_unknown_nodes() {
    use oss_quorum_log::{Refusal, Run};
    use oss_writer::log::quorum::{LogPeer, PeerError};

    let dir = TempDir::new("quorum-boot-peer");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    seed(&root, "true");
    let on = node(&root, Some(&copies));
    let id = caller(&root, true).opened(&on);
    let peer = log_peer(&root, &on);
    assert_eq!(peer.incarnation("n1"), Ok(id));
    let run = |incarnation, first, frames: &[&[u8]]| {
        let frames = frames.to_vec();
        peer.append_run(
            "n1",
            &Run {
                writer: "w",
                epoch: 1,
                incarnation,
                start: 0,
                first,
                lac: first.checked_sub(1),
                trim: 0,
                frames: &frames,
            },
        )
    };
    let landed = run(id, 0, &[b"zero", b"one"]).unwrap();
    assert_eq!((landed.through, landed.refusal), (Some(1), None));
    let other = run([9; 16], 2, &[b"two"]).unwrap();
    assert_eq!(other.refusal, Some(Refusal::WrongIncarnation));
    let mismatch = run(id, 1, &[b"ONE"]).unwrap();
    assert_eq!(mismatch.refusal, Some(Refusal::Mismatch));
    assert!(matches!(peer.incarnation("n9"), Err(PeerError::Failed(_))));
    drop(on);

    let dir = TempDir::new("quorum-boot-peer-off");
    let root = dir.path().join("store");
    seed(&root, "false");
    let off = node(&root, Some(&dir.path().join("copies")));
    let peer = log_peer(&root, &off);
    assert_eq!(peer.incarnation("n1"), Err(PeerError::Off));
    let frames: [&[u8]; 1] = [b"x"];
    let ask = Run {
        writer: "w",
        epoch: 1,
        incarnation: [0; 16],
        start: 0,
        first: 0,
        lac: None,
        trim: 0,
        frames: &frames,
    };
    assert_eq!(peer.append_run("n1", &ask), Err(PeerError::Off));
}

#[test]
fn a_peer_that_never_answers_fails_the_run_within_the_timeout() {
    use oss_quorum_log::Run;
    use oss_writer::log::quorum::{LogPeer, PeerError};

    let dir = TempDir::new("quorum-boot-silent");
    let root = dir.path().join("store");
    seed(&root, "true");
    // Accepts the connection and never says a word.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap();
    let held = std::thread::spawn(move || {
        let conn = silent.accept();
        std::thread::sleep(Duration::from_secs(3));
        drop(conn);
    });
    let caller = caller(&root, true);
    let process = oss_node::quorum_peer::PeerProcess {
        node_id: "n1".to_owned(),
        ephemeral_id: "e1".to_owned(),
        address,
    };
    let peer = oss_node::quorum_peer::TransportLogPeer::new(
        Arc::new(caller.client),
        Arc::new(caller.auth.unwrap()),
        Box::new(move |_: &str| Some(process.clone())),
        Duration::from_millis(300),
        budget(),
    );
    let frames: [&[u8]; 1] = [b"x"];
    let started = Instant::now();
    let answer = peer.append_run(
        "n1",
        &Run {
            writer: "w",
            epoch: 1,
            incarnation: [0; 16],
            start: 0,
            first: 0,
            lac: None,
            trim: 0,
            frames: &frames,
        },
    );
    assert!(matches!(answer, Err(PeerError::Failed(_))), "{answer:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited {:?}",
        started.elapsed()
    );
    held.join().unwrap();
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 64 << 20)
            .unwrap(),
    )
}
