//! docs/specs/ebs-copy-confirm AC-23: a booted node answers signed copy
//! confirmations `Off` by default, and with `OSS_EBS_COPY_CONFIRM` on
//! confirms through its holder once it holds its lease; a second process
//! with the same node id is refused at start and leaves the first's holdings
//! record its own.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::{
    COPY_CONFIRM_ACTION, CopyConfirmRequest, CopyConfirmResponse, Refusal,
};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, Client, ClientConfig, PeerId};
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

fn node(root: &Path, copies: &Path, confirm: &str) -> Result<Node, oss_node::boot::BootError> {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_EBS_COPY_CONFIRM" => Some(confirm.to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid"))
}

/// Sends `request` to `node`, signed with the cluster's transport secret.
fn confirm(node: &Node, root: &Path, request: &CopyConfirmRequest) -> CopyConfirmResponse {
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
    let mut message = Vec::new();
    request
        .write(&mut Output::new(&mut message, 1 << 20))
        .unwrap();
    let mac = auth
        .sign(
            COPY_CONFIRM_ACTION,
            &message,
            &node.transport_identity(),
            &[],
        )
        .unwrap();
    let headers = [(MAC_HEADER.to_owned(), mac)];
    let peer = PeerId {
        address: node.transport_addr(),
        ephemeral_id: Some(node.ephemeral_id().to_owned()),
    };
    let call = Call {
        action: COPY_CONFIRM_ACTION,
        headers: &headers,
        compress: false,
        deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
    };
    let answer = client.call(&peer, call, |out| out.bytes(&message)).unwrap();
    CopyConfirmResponse::read(&mut Input::new(answer.message())).unwrap()
}

fn request(index_uuid: &str) -> CopyConfirmRequest {
    CopyConfirmRequest {
        parent: TaskId::EMPTY,
        index_uuid: index_uuid.to_owned(),
        shard: 0,
        term: 1,
        generation: 1,
        base: None,
        files: Vec::new(),
    }
}

#[test]
fn off_by_default_a_confirmation_is_refused_off() {
    let dir = TempDir::new("ebs-confirm-off");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    let node = node(&root, &copies, "false").expect("starts");
    assert_eq!(
        confirm(&node, &root, &request("u1")),
        CopyConfirmResponse::Refused(Refusal::Off)
    );
}

#[test]
fn on_the_holder_confirms_and_a_duplicate_process_leaves_it_owning_its_record() {
    let dir = TempDir::new("ebs-confirm-on");
    let root = dir.path().join("store");
    let a = node(&root, &dir.path().join("copies-a"), "true").expect("starts");
    let confirmed = CopyConfirmResponse::Confirmed {
        ephemeral_id: a.ephemeral_id().to_owned(),
    };
    assert_eq!(confirm(&a, &root, &request("u1")), confirmed);
    assert_eq!(
        confirm(&a, &root, &request("u/1")),
        CopyConfirmResponse::Refused(Refusal::CopyFailed)
    );
    // Another process with the same node id is refused at start, and has
    // not taken the record away.
    assert!(node(&root, &dir.path().join("copies-b"), "true").is_err());
    assert_eq!(confirm(&a, &root, &request("u2")), confirmed);
}
