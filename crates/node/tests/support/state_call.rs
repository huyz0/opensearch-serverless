//! Signed calls to a booted node's state groups, for tests that boot
//! several nodes with the state role.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::Node;
use oss_state::command::Reply;
use oss_state::wire::{Request, decode_reply, encode_request};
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

/// Sends `request` to `group` on `node`, signed with the transport secret
/// in the bucket at `root`; `None` when there is no answer.
pub fn call_group(node: &Node, root: &Path, group: u64, request: &Request) -> Option<Reply> {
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
