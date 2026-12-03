//! The cluster-wide listing over fake peers.

use std::sync::Arc;
use std::time::Duration;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::actions::tasks::{TaskRequest, TaskResponse};

use super::super::task_forward::TaskSend;
use super::super::tasks::Tasks;
use crate::forward::ForwardError;

/// Answers each peer's listing from a table: a body, a status, or a failure.
struct Peers(Vec<(&'static str, Option<(u16, &'static str)>)>);

impl TaskSend for Peers {
    fn call(&self, node: &str, request: TaskRequest) -> Result<TaskResponse, ForwardError> {
        self.call_within(node, request, Duration::from_secs(1))
    }

    fn call_within(
        &self,
        node: &str,
        request: TaskRequest,
        _: Duration,
    ) -> Result<TaskResponse, ForwardError> {
        assert_eq!(request.number, 0, "a listing");
        assert_eq!(request.actions.as_deref(), Some("cluster:*"));
        match self.0.iter().find(|(id, _)| *id == node).and_then(|p| p.1) {
            Some((status, body)) => Ok(TaskResponse {
                status,
                body: body.to_owned(),
            }),
            None => Err(ForwardError::Gone),
        }
    }

    fn peers(&self) -> Vec<String> {
        self.0.iter().map(|(id, _)| (*id).to_owned()).collect()
    }
}

fn tasks(peers: Peers) -> Tasks {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 32 << 20)
        .expect("fits");
    let t = Tasks::new("n1", &MemoryBudget::new(&config), 1_000);
    t.set_forward(Arc::new(peers));
    t
}

// docs/specs/job-framework AC-13
#[test]
fn every_node_answers_in_one_body_and_a_silent_one_is_named() {
    let t = tasks(Peers(vec![
        ("n1", None),
        (
            "n2",
            Some((200, r#"{"nodes":{"n2":{"name":"n2","tasks":{}}}}"#)),
        ),
        ("n3", None),
        ("n4", Some((503, "{}"))),
        ("n5", Some((200, "not json"))),
    ]));
    let (id, _) = t
        .start_scheduled("cluster:scheduled/x", "x", None, 5)
        .expect("room");
    let body = t.list_all(Some("cluster:*"), false, None, 6);
    let v: serde_json::Value = serde_json::from_str(&body).expect("one json document");
    let nodes = v["nodes"].as_object().expect("nodes");
    let mut names: Vec<&String> = nodes.keys().collect();
    names.sort();
    assert_eq!(names, ["n1", "n2"], "{body}");
    assert!(
        nodes["n1"]["tasks"]
            .as_object()
            .expect("tasks")
            .contains_key(&format!("n1:{id}"))
    );
    let failed: Vec<&str> = v["node_failures"]
        .as_array()
        .expect("failures")
        .iter()
        .map(|f| f["node_id"].as_str().expect("id"))
        .collect();
    assert_eq!(failed, ["n3", "n4", "n5"], "{body}");
}

// docs/specs/job-framework AC-13
#[test]
fn with_no_peers_the_answer_is_this_nodes_alone_and_has_no_failures() {
    let t = tasks(Peers(vec![("n1", None)]));
    let body = t.list_all(None, false, None, 6);
    assert!(!body.contains("node_failures"), "{body}");
    assert_eq!(body, t.running_json(None, 6));
}
