//! docs/specs/ebs-state-role AC-45/AC-46: three booted voters and a booted
//! joiner (`serverless.state.join`, `serverless.state.id`). The operator
//! names the joiner in the wanted members of the root group over HTTP; the
//! root's leader adds it as a learner, it catches up over the signed
//! transport, and it is promoted to a voter.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "support/seed.rs"]
mod seed;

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
use oss_state::command::{Query, Reply};
use oss_state::members::Members;
use oss_state::wire::{Request, decode_reply, encode_request};
use oss_testkit as _;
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

const VOTERS: &str = "1=a,2=b,3=c";

fn boot(root: &Path, id: &str, joiner: bool) -> (Node, TempDir) {
    let copies = TempDir::new(&format!("state-joiner-{id}"));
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
        "serverless.state.voters" if !joiner => Some(VOTERS.to_owned()),
        "serverless.state.join" if joiner => Some(VOTERS.to_owned()),
        "serverless.state.id" if joiner => Some("4".to_owned()),
        "serverless.state.membership.interval_millis" => Some("200".to_owned()),
        _ => None,
    };
    (start(&seed::node_config(lookup)).expect("boots"), copies)
}

fn members(node: &Node, root: &Path) -> Option<Members> {
    match call_group(node, root, 1, &Request::Query(Query::Members))? {
        Reply::Members(bytes) => Members::decode(bytes.get(1..)?),
        _ => None,
    }
}

#[test]
fn a_booted_joiner_named_in_the_wanted_members_becomes_a_voter_of_the_root_group() {
    let root = TempDir::new("state-joiner");
    let store = FsStore::new(root.path()).unwrap();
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
    let voters: Vec<(Node, TempDir)> = ["a", "b", "c"]
        .iter()
        .map(|id| boot(root.path(), id, false))
        .collect();
    let (_joiner, _joiner_dir) = boot(root.path(), "d", true);
    let deadline = Instant::now() + Duration::from_secs(120);
    let led = |nodes: &[(Node, TempDir)]| -> Option<Members> {
        nodes.iter().find_map(|(n, _)| members(n, root.path()))
    };
    while led(&voters).is_none_or(|m| m.voters.len() != 3) {
        assert!(Instant::now() < deadline, "the root group never led");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The operator names four members; the group follows by itself.
    let wanted = "1=a,2=b,3=c,4=d";
    let mut put = false;
    while !led(&voters).is_some_and(|m| m.voters.contains(&4)) {
        assert!(Instant::now() < deadline, "the joiner never became a voter");
        if !put {
            put = voters.iter().any(|(n, _)| {
                support::request(
                    n.addr(),
                    "PUT",
                    "/_serverless/state/members",
                    Some(wanted.as_bytes()),
                )
                .status
                    == 200
            });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let m = led(&voters).unwrap();
    assert_eq!(m.voters.len(), 4, "{m:?}");
    assert!(m.learners.is_empty(), "{m:?}");
}
