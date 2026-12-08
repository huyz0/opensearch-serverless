use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget};
use oss_transport::actions::tasks::TaskResponse;
use oss_transport::actions::tasks::bulk_cancel::{
    BULK_CANCEL_ACTION, BulkCancelRequest, BulkCancelResponse,
};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::*;
use crate::by_query::TaskHandler;

fn registry(bytes: usize) -> Arc<Tasks> {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, bytes)
        .expect("fits");
    Arc::new(Tasks::new("n1", &MemoryBudget::new(&config), 1_000))
}

fn peer_cancel(handler: &TaskHandler, call: &BulkCancelRequest) -> TaskResponse {
    let mut message = Vec::new();
    call.write(&mut Output::new(&mut message, 4 << 10))
        .expect("write");
    let mut reply = Vec::new();
    handler
        .handle(
            &Request {
                action: BULK_CANCEL_ACTION,
                variable: &VariableHeader::default(),
                message: &message,
                version: WireVersion::SHELL,
            },
            &mut Output::new(&mut reply, 1 << 18),
        )
        .expect("handles matching cancellation");
    BulkCancelResponse::read(&mut Input::new(&reply))
        .expect("reply")
        .response
}

#[test]
fn a_forwarded_bulk_cancellation_observes_the_same_owner_scope() {
    let registry = registry(2 << 20);
    let (alice, alice_cancel) = registry
        .start_scheduled("cluster:search/job", "alice's read", Some("alice"), 0)
        .expect("room");
    let (_, bob_cancel) = registry
        .start_scheduled("cluster:search/job", "bob's read", Some("bob"), 0)
        .expect("room");
    let (_, scheduler_cancel) = registry
        .start_scheduled(
            "cluster:scheduled/maintenance",
            "ownerless system work",
            None,
            0,
        )
        .expect("room");
    let handler = TaskHandler::new(registry);
    let request = |number| BulkCancelRequest::Cancel {
        number,
        actions: None,
        viewer: "bob".to_owned(),
        parent_filtered: false,
    };
    let reply = peer_cancel(
        &handler,
        &request(Some(i64::try_from(alice).expect("number"))),
    );
    assert_eq!(reply.status, 404, "{}", reply.body);
    assert!(!alice_cancel.load(Ordering::Relaxed));
    let reply = peer_cancel(&handler, &request(None));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body.matches("\"cancelled\":true").count(), 1);
    assert!(bob_cancel.load(Ordering::Relaxed));
    assert!(!scheduler_cancel.load(Ordering::Relaxed));
    assert!(!alice_cancel.load(Ordering::Relaxed));
}

#[test]
fn a_bulk_wait_returns_the_cancellation_after_the_task_leaves_the_registry() {
    let registry = registry(2 << 20);
    let (task, flag) = registry
        .start_scheduled("cluster:search/job", "held", Some("owner"), 0)
        .expect("room");
    let receipt = std::thread::scope(|scope| {
        let registry = &registry;
        scope.spawn(move || {
            let until = Instant::now()
                .checked_add(Duration::from_secs(3))
                .expect("deadline");
            while !flag.load(Ordering::Relaxed) {
                assert!(Instant::now() < until, "cancellation flag not set");
                std::thread::sleep(Duration::from_millis(1));
            }
            registry.finish_scheduled(task);
        });
        let receipt = registry
            .cancel_matching(None, None, Some("owner"), false, 1)
            .expect("cancel");
        registry
            .wait_for_cancelled(&receipt.ids, Some("owner"), Duration::from_secs(3))
            .expect("wait");
        receipt
    });
    assert!(registry.lock().running.is_empty());
    assert!(receipt.body.contains(&format!("\"n1:{task}\"")));
}

#[test]
fn refusing_the_response_reservation_does_not_cancel_any_task() {
    let registry = registry(CANCEL_REPLY_BYTES);
    let (_, flag) = registry
        .start_scheduled("cluster:search/job", "held", Some("owner"), 0)
        .expect("room");
    let result = registry.cancel_matching(None, None, Some("owner"), false, 1);
    assert!(matches!(result, Err(error) if error.status() == 429));
    assert!(!flag.load(Ordering::Relaxed));
}

#[test]
fn repeating_a_cancellation_preserves_its_first_timestamp() {
    let registry = registry(2 << 20);
    let (id, _) = registry
        .start_scheduled("cluster:search/job", "held", Some("owner"), 1)
        .expect("room");
    registry
        .cancel_as(id, Some("owner"), 20)
        .expect("named cancellation");
    let receipt = registry
        .cancel_matching(None, None, Some("owner"), false, 40)
        .expect("bulk cancellation");
    let body: serde_json::Value = serde_json::from_str(&receipt.body).expect("JSON");
    assert_eq!(
        body["nodes"]["n1"]["tasks"][format!("n1:{id}")]["cancellation_time_millis"],
        20
    );
}

#[test]
fn a_local_bulk_cancel_only_changes_explicitly_owned_tasks() {
    let registry = registry(2 << 20);
    let (_, scheduler) = registry
        .start_scheduled("cluster:scheduled/maintenance", "system", None, 1)
        .expect("room");
    let (_, caller) = registry
        .start_scheduled("cluster:search/job", "user job", Some(""), 1)
        .expect("room");
    registry
        .cancel_matching(None, None, Some(""), false, 2)
        .expect("local cancellation");
    assert!(!scheduler.load(Ordering::Relaxed));
    assert!(caller.load(Ordering::Relaxed));
}

#[test]
fn receipt_keys_escape_the_node_id() {
    let cfg = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 2 << 20)
        .expect("fits");
    let node_id = r#"node"with\escapes"#;
    let registry = Tasks::new(node_id, &MemoryBudget::new(&cfg), 1_000);
    let (id, _) = registry
        .start_scheduled("cluster:search/job", "held", Some("user"), 1)
        .expect("room");
    let receipt = registry
        .cancel_matching(None, None, Some("user"), false, 2)
        .expect("cancel");
    let body: serde_json::Value = serde_json::from_str(&receipt.body).expect("JSON");
    assert_eq!(
        body["nodes"][node_id]["tasks"][format!("{node_id}:{id}")]["id"],
        id
    );
}
