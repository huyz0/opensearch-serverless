//! docs/specs/node-tasks AC-9: a task id of another node is answered by that
//! node over the transport, signed.

// ARITH: offsets into a reply are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_format::NodeLease;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::by_query::{TaskForwarder, TaskHandler};
use oss_node::push_link::Leases;
use oss_transport::actions::tasks::{
    TASK_DELETE_RESULT_ACTION, TASKS_ACTION, bulk_cancel::BULK_CANCEL_ACTION,
};
use oss_transport::auth::{AuthConfig, Authenticator, Guarded, SecretSource, Secrets, identity};
use oss_transport::client::{Client, ClientConfig};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::server::{Handlers, Server, ServerConfig};
use oss_transport::version::WireVersion;

use super::by_query_rig::{QUERY, Rig, call, put, requests, rig_as};
use oss_coordinator::docs::by_query::Hit;

const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: SECRET.to_owned(),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

fn auth(who: &str) -> Arc<Authenticator> {
    Arc::new(Authenticator::new(
        AuthConfig {
            identity: who.to_owned(),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(|| 1_000_000),
    ))
}

struct Fixed(Arc<[NodeLease]>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0)
    }
}

pub(crate) fn transport_budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 64 << 20)
            .expect("fits"),
    )
}

/// The transport door of `owner`'s tasks, as node `owner`.
pub(crate) fn door(owner: &Rig) -> Server {
    let mut handlers: Handlers = HashMap::new();
    for action in [TASKS_ACTION, TASK_DELETE_RESULT_ACTION, BULK_CANCEL_ACTION] {
        handlers.insert(
            action.into(),
            Arc::new(Guarded::new(
                auth(&identity("owner", "eph")),
                TaskHandler::new(Arc::clone(&owner.tasks)),
            )),
        );
    }
    let node = DiscoveryNode {
        name: "owner".into(),
        id: "owner".into(),
        ephemeral_id: "eph".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: "127.0.0.1".parse().expect("ip"),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: vec![NodeRole::data()],
        version: WireVersion::SHELL,
    };
    Server::bind(
        "127.0.0.1:0".parse().expect("addr"),
        ServerConfig::new(node, "cluster", 4),
        transport_budget(),
        handlers,
    )
    .expect("binds")
}

pub(crate) fn asker_for(door: Option<&Server>) -> Rig {
    let asker = rig_as("asker");
    if let Some(door) = door {
        let lease = NodeLease::new("owner", "eph", &door.address().to_string(), 2_000_000);
        asker.tasks.set_forward(Arc::new(TaskForwarder::new(
            Arc::new(Client::new(ClientConfig::default(), transport_budget())),
            auth("asker"),
            Fixed(vec![lease].into()),
        )));
    }
    asker
}

fn start_task(owner: &Rig) -> String {
    let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(owner, id)).collect();
    *owner.matches.hits.lock().unwrap() = hits;
    owner.matches.close();
    let reply = call(
        owner,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    );
    let text = reply.text();
    let at = text.find(r#""task":""#).expect("task") + 8;
    text[at..].split('"').next().expect("id").to_owned()
}

// docs/specs/node-tasks AC-9
#[test]
fn another_nodes_task_is_read_and_cancelled_through_it() {
    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let id = start_task(&owner);
    assert!(id.starts_with("owner:"), "{id}");
    let running = call(&asker, "GET", &format!("/_tasks/{id}"), None);
    assert_eq!(running.status, 200, "{}", running.text());
    assert!(
        running.text().contains(r#""completed":false"#),
        "{}",
        running.text()
    );
    assert!(
        running.text().contains(r#""node":"owner""#),
        "{}",
        running.text()
    );
    let cancel = call(&asker, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    owner.matches.open();
    let until = Instant::now() + Duration::from_secs(10);
    let done = loop {
        let text = call(&asker, "GET", &format!("/_tasks/{id}"), None).text();
        if text.contains(r#""completed":true"#) {
            break text;
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(done.contains(r#""canceled":"by user request""#), "{done}");
    // The owner's refusal comes back as it gave it, with its status.
    let gone = call(&asker, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(gone.status, 404, "{}", gone.text());
    let unknown = call(&asker, "GET", "/_tasks/owner:5", None);
    assert_eq!(unknown.status, 404, "{}", unknown.text());
    assert!(unknown.text().contains("isn't found"), "{}", unknown.text());
}

// docs/specs/node-tasks AC-9
#[test]
fn a_node_that_cannot_be_reached_is_not_found() {
    let nowhere = asker_for(None);
    let reply = call(&nowhere, "GET", "/_tasks/owner:5", None);
    assert_eq!(reply.status, 404, "{}", reply.text());
    assert!(reply.text().contains("cannot reach"), "{}", reply.text());
    // A lease for another node: no live node holds the id's node.
    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let other = call(&asker, "GET", "/_tasks/stranger:5", None);
    assert_eq!(other.status, 404, "{}", other.text());
    assert!(other.text().contains("cannot reach"), "{}", other.text());
}

#[test]
fn task_delete_relays_to_the_owner_and_returns_the_stock_envelopes() {
    use oss_blob::{BlobStore, S3Op};

    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let id = start_task(&owner);
    let path = format!("/_tasks/{id}");
    let filtered = format!("{path}?filter_path=acknowledged");
    let pending = call(&asker, "DELETE", &filtered, None);
    assert_eq!(pending.status, 409, "{}", pending.text());
    assert!(pending.text().contains("use the cancel tasks API"));

    owner.matches.open();
    let done = call(
        &asker,
        "GET",
        &format!("{path}?wait_for_completion=true"),
        None,
    );
    assert_eq!(done.status, 200, "{}", done.text());
    assert!(done.text().contains(r#""completed":true"#));

    let counts = |r: &Rig| S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = (counts(&asker), counts(&owner));
    let unknown = call(&asker, "DELETE", &format!("{path}?timeout=1s"), None);
    assert_eq!(unknown.status, 400, "{}", unknown.text());
    assert!(unknown.text().contains("unrecognized parameter: [timeout]"));
    let invalid = call(&asker, "DELETE", "/_tasks/not-a-task", None);
    assert_eq!(invalid.status, 400, "{}", invalid.text());
    assert!(invalid.text().contains("malformed task id not-a-task"));
    let removed = call(&asker, "DELETE", &path, None);
    assert_eq!(
        (removed.status, removed.text().as_str()),
        (200, r#"{"acknowledged":true}"#)
    );
    let absent = call(&asker, "DELETE", &filtered, None);
    assert_eq!(absent.status, 404, "{}", absent.text());
    assert!(
        absent
            .text()
            .contains("isn't running and hasn't stored its results")
    );
    assert_eq!(call(&owner, "GET", &path, None).status, 404);
    let overflow = call(&asker, "DELETE", "/_tasks/owner:9223372036854775808", None);
    assert_eq!(overflow.status, 400, "{}", overflow.text());
    assert!(
        overflow.text().contains("number_format_exception"),
        "{}",
        overflow.text()
    );
    let negative = call(&asker, "DELETE", "/_tasks/owner:-2", None);
    assert_eq!(negative.status, 404, "{}", negative.text());
    assert!(
        negative.text().contains("task [owner:-2]"),
        "{}",
        negative.text()
    );
    for missing in ["/_tasks/unset", "/_tasks/owner:-1"] {
        let id = call(&asker, "DELETE", missing, None);
        assert_eq!(id.status, 400, "{}", id.text());
        assert!(
            id.text().contains("action_request_validation_exception"),
            "{}",
            id.text()
        );
    }
    let missing_owner = call(&asker, "DELETE", "/_tasks/absent:23", None);
    assert_eq!(missing_owner.status, 404, "{}", missing_owner.text());
    assert!(missing_owner.text().contains(r#""caused_by""#));
    assert_eq!((counts(&asker), counts(&owner)), before);
}

#[test]
fn bulk_cancel_reaches_the_selected_owner_over_the_signed_transport() {
    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let id = start_task(&owner);
    let before = requests(&asker);
    let response = call(
        &asker,
        "POST",
        "/_tasks/_cancel?nodes=owner&actions=indices:*/delete/byquery&group_by=none",
        None,
    );
    owner.matches.open();
    assert_eq!(response.status, 200, "{}", response.text());
    let body: serde_json::Value = serde_json::from_str(&response.text()).expect("task groups");
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1, "{body}");
    assert_eq!(tasks[0]["node"], "owner", "{body}");
    assert_eq!(
        tasks[0]["id"].as_u64(),
        id.split_once(':').and_then(|(_, n)| n.parse().ok())
    );
    assert_eq!(tasks[0]["cancelled"], true, "{body}");
    assert_eq!(
        requests(&asker),
        before,
        "a peer cancellation uses the held lease"
    );
}

#[test]
fn bulk_cancel_reports_a_missing_task_on_a_live_peer() {
    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let before = [requests(&asker), requests(&owner)];
    let response = call(
        &asker,
        "POST",
        "/_tasks/_cancel?task_id=owner:10000000000",
        None,
    );
    assert_eq!(response.status, 200, "{}", response.text());
    let body: serde_json::Value = serde_json::from_str(&response.text()).expect("task failures");
    assert_eq!(
        body,
        serde_json::json!({
            "nodes": {},
            "node_failures": [{
                "type": "failed_node_exception",
                "reason": "Failed node [owner]",
                "node_id": "owner",
                "caused_by": {
                    "type": "resource_not_found_exception",
                    "reason": "task [owner:10000000000] is not found",
                },
            }],
        })
    );
    assert_eq!([requests(&asker), requests(&owner)], before);
}

#[test]
fn bulk_cancel_dispatches_a_peer_before_waiting_for_the_local_task() {
    let owner = rig_as("owner");
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let peer_task = start_task(&owner);
    start_task(&asker);
    let (response, peer_dispatched) = std::thread::scope(|scope| {
        let release = scope.spawn(|| {
            let until = Instant::now() + Duration::from_secs(7);
            let seen = loop {
                let reply = call(&owner, "GET", &format!("/_tasks/{peer_task}"), None);
                if reply.text().contains(r#""cancelled":true"#) {
                    break true;
                }
                if Instant::now() >= until {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            owner.matches.open();
            asker.matches.open();
            seen
        });
        let response = call(
            &asker,
            "POST",
            "/_tasks/_cancel?wait_for_completion=true",
            None,
        );
        (response, release.join().expect("released both gates"))
    });
    assert!(
        peer_dispatched,
        "the peer received cancellation while the local task was held"
    );
    assert_eq!(response.status, 200, "{}", response.text());
    let body: serde_json::Value = serde_json::from_str(&response.text()).expect("task groups");
    assert!(body["nodes"]["owner"]["tasks"].is_object(), "{body}");
    assert!(body["nodes"]["asker"]["tasks"].is_object(), "{body}");
    assert!(body.get("node_failures").is_none(), "{body}");
}

#[test]
fn every_peer_wave_is_cancelled_before_any_completion_wait() {
    use oss_node::by_query::TaskSend;
    use oss_node::forward::ForwardError;
    use oss_rest::RestError;
    use oss_transport::actions::tasks::bulk_cancel::{BulkCancelRequest, BulkCancelResponse};
    use oss_transport::actions::tasks::{TaskRequest, TaskResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PEERS: usize = 33;

    #[derive(Default)]
    struct Waves {
        cancelled: AtomicUsize,
        waited: AtomicUsize,
    }

    impl TaskSend for Waves {
        fn call(&self, _: &str, _: TaskRequest) -> Result<TaskResponse, ForwardError> {
            Err(ForwardError::BadAnswer)
        }

        fn cancel_peers(
            &self,
            _: Option<&str>,
            _: &str,
            admit: &mut dyn FnMut(usize) -> Result<(), RestError>,
        ) -> Result<Vec<String>, RestError> {
            admit(PEERS.saturating_mul(128))?;
            Ok((0..PEERS).map(|i| format!("owner-{i:02}")).collect())
        }

        fn cancel_selected(
            &self,
            owner: &str,
            request: BulkCancelRequest,
            _: Duration,
        ) -> Result<BulkCancelResponse, ForwardError> {
            let response = match request {
                BulkCancelRequest::Cancel { .. } => {
                    self.cancelled.fetch_add(1, Ordering::SeqCst);
                    BulkCancelResponse {
                        response: TaskResponse {
                            status: 200,
                            body: serde_json::json!({
                                "nodes": {
                                    (owner): {"tasks": {(format!("{owner}:7")): {"id": 7, "cancelled": true}}}
                                },
                            }).to_string(),
                        },
                        ids: vec![7],
                    }
                }
                BulkCancelRequest::Wait { ids, .. } => {
                    assert_eq!(self.cancelled.load(Ordering::SeqCst), PEERS);
                    assert_eq!(ids, [7]);
                    self.waited.fetch_add(1, Ordering::SeqCst);
                    BulkCancelResponse {
                        response: TaskResponse {
                            status: 200,
                            body: String::new(),
                        },
                        ids: Vec::new(),
                    }
                }
            };
            Ok(response)
        }
    }

    let asker = rig_as("asker");
    let waves = Arc::new(Waves::default());
    asker.tasks.set_forward(waves.clone());
    let answer = call(
        &asker,
        "POST",
        "/_tasks/_cancel?wait_for_completion=true&group_by=none",
        None,
    );
    assert_eq!(answer.status, 200, "{}", answer.text());
    let body: serde_json::Value = serde_json::from_str(&answer.text()).expect("tasks");
    assert_eq!(body["tasks"].as_array().expect("tasks").len(), PEERS);
    assert!(body.get("node_failures").is_none(), "{body}");
    assert_eq!(waves.cancelled.load(Ordering::SeqCst), PEERS);
    assert_eq!(waves.waited.load(Ordering::SeqCst), PEERS);
}

#[test]
fn bulk_cancel_reports_a_missing_task_on_the_receiving_node() {
    let r = rig_as("local");
    let before = requests(&r);
    let reply = call(
        &r,
        "POST",
        "/_tasks/_cancel?task_id=local:9223372036854775807",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "nodes": {},
            "node_failures": [{
                "type": "failed_node_exception",
                "reason": "Failed node [local]",
                "node_id": "local",
                "caused_by": {
                    "type": "resource_not_found_exception",
                    "reason": "task [local:9223372036854775807] is not found"
                }
            }]
        })
    );
    assert_eq!(requests(&r), before);
}
