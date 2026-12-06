use std::sync::Arc;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::actions::tasks::{TASKS_ACTION, TaskRequest, TaskResponse};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::Tasks;
use crate::by_query::TaskHandler;

fn tasks() -> Arc<Tasks> {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 32 << 20)
        .expect("fits");
    Arc::new(Tasks::new("n1", &MemoryBudget::new(&config), 1_000))
}

/// What the peer handler answers to `request`.
fn ask(handler: &TaskHandler, request: &TaskRequest) -> TaskResponse {
    let mut message = Vec::new();
    request
        .write(&mut Output::new(&mut message, 256))
        .expect("write");
    let variable = VariableHeader::default();
    let mut sink = Vec::new();
    handler
        .handle(
            &Request {
                action: TASKS_ACTION,
                variable: &variable,
                message: &message,
                version: WireVersion::SHELL,
            },
            &mut Output::new(&mut sink, 1 << 16),
        )
        .expect("handles");
    TaskResponse::read(&mut Input::new(&sink)).expect("answer")
}

fn call(number: u64, cancel: bool, viewer: Option<&str>) -> TaskRequest {
    TaskRequest {
        cancel,
        number,
        actions: None,
        viewer: None,
    }
    .for_viewer(viewer)
}

#[test]
fn a_peer_call_reaches_an_owned_task_only_as_its_owner() {
    let t = tasks();
    let (id, _) = t
        .start_scheduled("cluster:search/job", "j", Some("alice"), 0)
        .expect("room");
    let handler = TaskHandler::new(Arc::clone(&t));
    for viewer in [None, Some("bob"), Some("")] {
        let list = ask(&handler, &TaskRequest::list(None).for_viewer(viewer));
        assert!(!list.body.contains("search/job"), "{viewer:?}");
        assert_eq!(
            ask(&handler, &call(id, false, viewer)).status,
            404,
            "{viewer:?}"
        );
        assert_eq!(
            ask(&handler, &call(id, true, viewer)).status,
            404,
            "{viewer:?}"
        );
    }
    let list = ask(&handler, &TaskRequest::list(None).for_viewer(Some("alice")));
    assert!(list.body.contains("search/job"));
    assert_eq!(ask(&handler, &call(id, false, Some("alice"))).status, 200);
    assert_eq!(ask(&handler, &call(id, true, Some("alice"))).status, 200);
}

#[test]
fn a_listing_of_every_node_shows_the_viewers_tasks_only() {
    let t = tasks();
    t.start_scheduled("cluster:search/job", "j", Some("alice"), 0)
        .expect("room");
    t.start_scheduled("cluster:scheduled/x", "s", None, 0)
        .expect("room");
    let seen = |viewer| t.list_all(None, false, viewer, 1);
    assert!(seen(Some("alice")).contains("search/job"));
    for viewer in [Some("bob"), None] {
        let body = seen(viewer);
        assert!(!body.contains("search/job"), "{viewer:?}");
        assert!(
            body.contains("cluster:scheduled/x"),
            "unowned tasks stay: {viewer:?}"
        );
    }
}

#[test]
fn task_delete_frees_only_a_completed_result_with_the_same_owner() {
    use super::ENTRY_BYTES;

    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, ENTRY_BYTES)
        .expect("fits");
    let t = Tasks::new("n1", &MemoryBudget::new(&config), 1_000);
    let (id, cancelled) = t
        .start_as("indices:data/write/delete/byquery", "d", Some("alice"), 0)
        .expect("one entry fits");
    let number = i64::try_from(id).expect("signed task number");
    let delete = |viewer| t.delete_result(number, viewer, 5);
    for viewer in [None, Some("bob")] {
        assert_eq!(delete(viewer).status, 404);
    }
    let running = delete(Some("alice"));
    assert_eq!(running.status, 409, "{}", running.body);
    assert!(running.body.contains("use the cancel tasks API"));
    assert!(!cancelled.load(std::sync::atomic::Ordering::Relaxed));

    t.finish(id, Ok("{}".into()), 3);
    assert_eq!(delete(Some("bob")).status, 404);
    assert_eq!(
        t.start("next", "d", 5).expect_err("still held").status(),
        429
    );
    let done = delete(Some("alice"));
    assert_eq!(
        (done.status, done.body.as_str()),
        (200, r#"{"acknowledged":true}"#)
    );
    assert_eq!(delete(Some("alice")).status, 404);
    assert_eq!(
        t.get_as(id, Some("alice"), 5).expect_err("gone").status(),
        404
    );
    t.start("next", "d", 5).expect("reservation released");
}

#[test]
fn a_delete_only_task_view_does_not_expose_ownerless_jobs() {
    let t = tasks();
    let (id, _) = t
        .start_scheduled("cluster:scheduled/maintenance", "job", None, 0)
        .expect("started");
    let number = i64::try_from(id).expect("signed task number");
    for viewer in [None, Some("operator"), Some("")] {
        assert_eq!(t.delete_result(number, viewer, 1).status, 404);
    }
}
