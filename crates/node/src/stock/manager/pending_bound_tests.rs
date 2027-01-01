//! The pending tasks requests and the metadata changes waiting for the
//! coordination thread are each bounded on their own, apart from the bytes
//! joins and checks share.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_wire::cluster_tasks::PendingClusterTasksRequest;
use oss_stock_wire::cluster_tasks::actions::PENDING;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::index_delete::{ACTION as DELETE, DeleteIndexRequest};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::node::TransportAddress;
use oss_transport::server::{Server, ServerConfig};
use oss_transport::stream::{Output, TaskId};

use super::super::handlers::{ADMIN_AT_ONCE, PENDING_AT_ONCE, handlers};
use super::super::rest::deadline;
use super::super::rest::health::compute::tests::recorded;

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

#[test]
fn past_the_bound_a_pending_tasks_request_is_rejected_at_once() {
    let mut body = Vec::new();
    PendingClusterTasksRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue::millis(30_000),
        local: false,
    }
    .write(&mut Output::new(&mut body, 1 << 10))
    .unwrap();
    bounded(PENDING, &body, PENDING_AT_ONCE);
}

#[test]
fn past_the_bound_an_index_delete_is_rejected_at_once() {
    let mut body = Vec::new();
    DeleteIndexRequest::new(vec!["a".into()])
        .write(&mut Output::new(&mut body, 1 << 10))
        .unwrap();
    bounded(DELETE, &body, ADMIN_AT_ONCE);
}

/// `at_once` requests of `action` are held, and the next is refused.
fn bounded(action: &'static str, body: &[u8], at_once: usize) {
    // A coordination thread that never takes its inbox.
    let (events, _inbox) = std::sync::mpsc::sync_channel(1024);
    let state = recorded(16);
    let port = oss_testkit::ports::spare_port();
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let id = state.nodes.cluster_manager.clone().unwrap();
    let mut node = state.nodes.nodes.get(&id).unwrap().clone();
    node.address = TransportAddress {
        ip: address.ip(),
        host: address.ip().to_string(),
        port: i32::from(port),
    };
    let config = ServerConfig::new(node.clone(), &state.cluster_name, 8);
    let _server =
        Server::bind(address, config, budget(), handlers(&events, 1 << 20, true)).unwrap();
    let client = Client::new(ClientConfig::default(), budget());
    let peer = PeerId {
        address,
        ephemeral_id: Some(node.ephemeral_id),
        zone: None,
    };
    let ask = |wait: Duration| {
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline: deadline(wait),
        };
        client.call(&peer, call, |out| out.bytes(body)).map(|_| ())
    };
    let waiting = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..at_once {
            scope.spawn(|| {
                waiting.fetch_add(1, Ordering::SeqCst);
                let answer = ask(Duration::from_secs(2));
                assert!(
                    !matches!(answer, Err(CallError::Remote(_))),
                    "held, not refused: {answer:?}"
                );
            });
        }
        while waiting.load(Ordering::SeqCst) < at_once {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(300));
        match ask(Duration::from_secs(1)) {
            Err(CallError::Remote(e)) => {
                let root = e.root();
                assert!(
                    root.message.as_deref().unwrap_or("").contains("too many"),
                    "{root:?}"
                );
            }
            other => panic!("one past the bound: {other:?}"),
        }
    });
}
