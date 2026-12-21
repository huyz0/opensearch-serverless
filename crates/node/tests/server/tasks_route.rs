//! docs/specs/node-tasks: `wait_for_completion=false`, `GET /_tasks` and
//! cancel over the by-query rig, the walk held at a gate.

// ARITH: offsets into a reply are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

mod rethrottle;

use std::time::{Duration, Instant};

use super::by_query_rig::{QUERY, Rig, call, call_as, put, requests, rig, source_of};
use crate::support;
use oss_coordinator::docs::by_query::Hit;
use oss_node::by_query::TaskSend;
use oss_node::forward::ForwardError;
use oss_node::job_loop::RunTasks;
use oss_transport::actions::tasks::{TaskRequest, TaskResponse};

pub(crate) fn task_id(reply: &support::Reply) -> String {
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    let at = text.find(r#""task":""#).expect("task") + 8;
    text[at..].split('"').next().expect("id").to_owned()
}

fn finished(r: &Rig, id: &str) -> String {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let text = call(r, "GET", &format!("/_tasks/{id}"), None).text();
        if text.contains(r#""completed":true"#) {
            return text;
        }
        assert!(Instant::now() < until, "still running: {text}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn reindex(extra: &str) -> String {
    format!(
        r#"{{"source":{{"index":"docs","query":{{"match":{{"n":1}}}}}},"dest":{{"index":"dest"}}{extra}}}"#
    )
}

pub(crate) fn hold_hits(r: &Rig) {
    let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
}

// docs/specs/node-tasks AC-1, AC-2, AC-7
#[test]
fn a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts() {
    let r = rig();
    hold_hits(&r);
    let before = requests(&r);
    let sync = call(&r, "POST", "/docs/_delete_by_query", Some(QUERY));
    assert_eq!(sync.status, 200, "{}", sync.text());
    let sync_requests = requests(&r) - before;
    // The same request again as a task, held at the gate.
    hold_hits(&r);
    r.matches.close();
    let before = requests(&r);
    let reply = call(
        &r,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    );
    let id = task_id(&reply);
    assert!(id.starts_with("node-1:"), "{id}");
    let running = call(&r, "GET", &format!("/_tasks/{id}"), None).text();
    for part in [
        r#""completed":false"#,
        r#""action":"indices:data/write/delete/byquery""#,
        r#""description":"delete-by-query [docs]""#,
        r#""cancellable":true"#,
    ] {
        assert!(running.contains(part), "{part} in {running}");
    }
    assert!(!running.contains(r#""response""#), "{running}");
    let listing = call(&r, "GET", "/_tasks", None).text();
    assert!(listing.contains(&id), "{listing}");
    // docs/specs/cat-tasks AC-1: the same task as a row of `_cat/tasks`.
    let cat = call(&r, "GET", "/_cat/tasks?v", None).text();
    assert!(
        cat.contains(&id) && cat.contains("indices:data/write/delete/byquery"),
        "{cat}"
    );
    let json = call(&r, "GET", "/_cat/tasks?format=json&h=task_id,action", None).text();
    assert!(json.contains(&format!(r#""task_id":"{id}""#)), "{json}");
    let none = call(
        &r,
        "GET",
        "/_tasks?actions=indices:data/write/reindex",
        None,
    )
    .text();
    assert!(!none.contains(&id), "{none}");
    r.matches.open();
    let done = finished(&r, &id);
    assert!(done.contains(r#""response":{"#), "{done}");
    assert!(done.contains(r#""total":2,"deleted":2"#), "{done}");
    assert!(
        !call(&r, "GET", "/_tasks", None).text().contains(&id),
        "a finished task is not listed"
    );
    assert_eq!(
        requests(&r) - before,
        sync_requests,
        "no blob request for the task"
    );
}

// docs/specs/node-tasks AC-1
#[test]
fn update_by_query_and_reindex_run_as_tasks_too() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    hold_hits(&r);
    let update = call(
        &r,
        "POST",
        "/docs/_update_by_query?wait_for_completion=false",
        Some(r#"{"query":{"match":{"n":1}},"script":{"source":"ctx._source.n += 4"}}"#),
    );
    let id = task_id(&update);
    let done = finished(&r, &id);
    assert!(done.contains(r#""updated":2"#), "{done}");
    assert!(done.contains("update/byquery"), "{done}");
    assert!(source_of(&r, "a").contains(r#""n":5"#));
    let copy = call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    );
    let done = finished(&r, &task_id(&copy));
    assert!(done.contains(r#""created":2"#), "{done}");
    assert!(done.contains("reindex from [docs] to [dest]"), "{done}");
    oss_reader::painless_switch::set_native_compile(false);
}

// docs/specs/node-tasks AC-3
#[test]
fn cancel_stops_a_running_task_and_a_finished_one_is_not_found() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    let cancel = call(&r, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    assert!(cancel.text().contains(&id), "{}", cancel.text());
    r.matches.open();
    let done = finished(&r, &id);
    assert!(done.contains(r#""canceled":"by user request""#), "{done}");
    assert!(done.contains(r#""created":0"#), "{done}");
    assert!(done.contains(r#""cancelled":true"#), "{done}");
    let again = call(&r, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(again.status, 404, "{}", again.text());
}

// docs/specs/node-tasks AC-4
#[test]
fn a_failing_task_has_an_error_and_a_refusal_stays_synchronous() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    hold_hits(&r);
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex(
            r#","script":{"source":"ctx._source.n = ctx.nope.x"}"#,
        )),
    ));
    let done = finished(&r, &id);
    assert!(
        done.contains(r#""error":{"#) && done.contains("script_exception"),
        "{done}"
    );
    let missing = call(
        &r,
        "POST",
        "/nope/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    );
    assert_eq!(missing.status, 404, "{}", missing.text());
    let bad = call(
        &r,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false&conflicts=bad",
        Some(QUERY),
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    oss_reader::painless_switch::set_native_compile(false);
}

// docs/specs/node-tasks AC-5
#[test]
fn the_thirty_third_running_task_is_refused() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let ids: Vec<String> = (0..32)
        .map(|_| {
            task_id(&call(
                &r,
                "POST",
                "/docs/_delete_by_query?wait_for_completion=false",
                Some(QUERY),
            ))
        })
        .collect();
    let over = call(
        &r,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    );
    assert_eq!(over.status, 429, "{}", over.text());
    assert!(over.text().contains("es_rejected_execution_exception"));
    r.matches.open();
    for id in ids {
        finished(&r, &id);
    }
}

// docs/specs/node-tasks AC-7
#[test]
fn another_nodes_or_a_malformed_id_is_refused() {
    let r = rig();
    let other = call(&r, "GET", "/_tasks/node-9:5", None);
    assert_eq!(other.status, 404, "{}", other.text());
    assert!(other.text().contains("node-9"), "{}", other.text());
    let own = call(&r, "GET", "/_tasks/node-1:5", None);
    assert_eq!(own.status, 404, "{}", own.text());
    let bad = call(&r, "GET", "/_tasks/junk", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
    let param = call(&r, "GET", "/_tasks?parent_task_id=node-1:1", None);
    assert_eq!(param.status, 400, "{}", param.text());
}

// docs/specs/node-tasks AC-10
#[test]
fn a_wait_for_completion_read_answers_when_the_task_ends_and_504s_at_its_timeout() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call(
        &r,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    ));
    // Held at the gate: the wait times out with core's 504.
    let started = Instant::now();
    let timeout = call(
        &r,
        "GET",
        &format!("/_tasks/{id}?wait_for_completion=true&timeout=300ms"),
        None,
    );
    assert_eq!(timeout.status, 504, "{}", timeout.text());
    assert!(
        timeout.text().contains("timeout_exception"),
        "{}",
        timeout.text()
    );
    assert!(
        timeout
            .text()
            .contains(&format!("Timed out waiting for completion of [{id}]")),
        "{}",
        timeout.text()
    );
    assert!(started.elapsed() >= Duration::from_millis(300));
    // Released while a wait is held: the wait answers with the finished task.
    let opener = {
        let matches = r.matches.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            matches.open();
        })
    };
    let done = call(
        &r,
        "GET",
        &format!("/_tasks/{id}?wait_for_completion=true&timeout=10s"),
        None,
    );
    opener.join().unwrap();
    assert_eq!(done.status, 200, "{}", done.text());
    assert!(
        done.text().contains(r#""completed":true"#),
        "{}",
        done.text()
    );
    // A kept task answers at once; a bad flag or an unknown task is refused.
    let again = call(
        &r,
        "GET",
        &format!("/_tasks/{id}?wait_for_completion=true"),
        None,
    );
    assert!(again.text().contains(r#""completed":true"#));
    let bad = call(
        &r,
        "GET",
        &format!("/_tasks/{id}?wait_for_completion=maybe"),
        None,
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    let gone = call(&r, "GET", "/_tasks/node-1:1?wait_for_completion=true", None);
    assert_eq!(gone.status, 404, "{}", gone.text());
}

// docs/specs/node-tasks AC-11
#[test]
fn a_running_task_has_a_status_that_the_finished_read_keeps() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call(
        &r,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    ));
    let running = call(&r, "GET", &format!("/_tasks/{id}"), None).text();
    assert!(running.contains(r#""status":{"total":"#), "{running}");
    let plain = call(&r, "GET", "/_tasks", None).text();
    assert!(!plain.contains(r#""status""#), "{plain}");
    let detailed = call(&r, "GET", "/_tasks?detailed=true", None).text();
    assert!(detailed.contains(r#""status":{"total":"#), "{detailed}");
    assert_eq!(call(&r, "GET", "/_tasks?detailed=maybe", None).status, 400);
    r.matches.open();
    let done = finished(&r, &id);
    assert!(
        done.contains(r#""status":{"total":2,"updated":0,"created":0,"deleted":2"#),
        "{done}"
    );
}

// docs/specs/job-framework AC-23: a task that belongs to a user is listed, read
// and cancelled over HTTP only for that user, with the principal the guard
// admitted.
#[test]
fn an_owned_task_is_listed_read_and_cancelled_only_for_its_owner() {
    let r = rig();
    let task = std::sync::Arc::clone(&r.tasks)
        .begin_action(
            "cluster:search/job",
            "asynchronous search [x]",
            Some("alice"),
        )
        .expect("room");
    let listing = |who: Option<&str>, target: &str| match who {
        Some(name) => call_as(&r, name, "GET", target, None),
        None => call(&r, "GET", target, None),
    };
    for target in ["/_tasks", "/_tasks?nodes=_all"] {
        assert!(
            listing(Some("alice"), target).text().contains("search/job"),
            "{target}"
        );
        for who in [Some("bob"), None] {
            let text = listing(who, target).text();
            assert!(!text.contains("search/job"), "{who:?} {target}: {text}");
        }
    }
    // The task's id is the first key of the `tasks` object.
    let text = listing(Some("alice"), "/_tasks").text();
    let at = text.find(r#""tasks":{""#).expect("tasks") + 10;
    let full = text[at..].split('"').next().expect("id").to_owned();
    let path = format!("/_tasks/{full}");
    for who in [Some("bob"), None] {
        assert_eq!(listing(who, &path).status, 404, "{who:?}");
        let cancel = match who {
            Some(name) => call_as(&r, name, "POST", &format!("{path}/_cancel"), None),
            None => call(&r, "POST", &format!("{path}/_cancel"), None),
        };
        assert_eq!(cancel.status, 404, "{who:?}");
    }
    assert_eq!(listing(Some("alice"), &path).status, 200);
    let cancel = call_as(&r, "alice", "POST", &format!("{path}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    drop(task);
}

// docs/specs/node-tasks AC-13: a by-query task, running and finished, is the
// submitter's alone.
#[test]
fn a_by_query_task_is_its_submitters_while_running_and_when_finished() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call_as(
        &r,
        "alice",
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    ));
    let path = format!("/_tasks/{id}");
    let seen_by = |who: Option<&str>, method: &str, target: &str| match who {
        Some(name) => call_as(&r, name, method, target, None),
        None => call(&r, method, target, None),
    };
    for who in [Some("bob"), None] {
        assert_eq!(seen_by(who, "GET", &path).status, 404, "{who:?}");
        assert_eq!(
            seen_by(who, "POST", &format!("{path}/_cancel")).status,
            404,
            "{who:?}"
        );
        assert!(!seen_by(who, "GET", "/_tasks").text().contains(&id));
    }
    assert!(
        seen_by(Some("alice"), "GET", "/_tasks")
            .text()
            .contains(&id)
    );
    r.matches.open();
    let until = Instant::now() + Duration::from_secs(10);
    while !seen_by(Some("alice"), "GET", &path)
        .text()
        .contains(r#""completed":true"#)
    {
        assert!(Instant::now() < until, "never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
    // The kept result is private too.
    for who in [Some("bob"), None] {
        assert_eq!(seen_by(who, "GET", &path).status, 404, "{who:?}");
    }
}

/// A peer that records every request it is sent and answers an empty listing.
#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<TaskRequest>>);

impl TaskSend for Recording {
    fn call(&self, _: &str, request: TaskRequest) -> Result<TaskResponse, ForwardError> {
        self.0.lock().unwrap().push(request);
        Ok(TaskResponse {
            status: 200,
            body: String::from(r#"{"nodes":{"peer":{"tasks":{}}}}"#),
        })
    }

    fn peers(&self) -> Vec<String> {
        vec![String::from("peer")]
    }
}

// docs/specs/node-tasks AC-13: the user travels on every call this node makes
// to a peer for a caller, so the owner of a task reaches it through any node.
#[test]
fn a_call_to_a_peer_names_the_user_who_asked() {
    let r = rig();
    let peer = std::sync::Arc::new(Recording::default());
    r.tasks.set_forward(std::sync::Arc::clone(&peer) as _);
    for (method, target) in [
        ("GET", "/_tasks/peer:5"),
        ("POST", "/_tasks/peer:5/_cancel"),
        ("GET", "/_tasks?nodes=_all"),
    ] {
        call_as(&r, "alice", method, target, None);
    }
    call(&r, "GET", "/_tasks/peer:6", None);
    let sent = peer.0.lock().unwrap();
    let viewers: Vec<(u64, bool, Option<&str>)> = sent
        .iter()
        .map(|q| (q.number, q.cancel, q.viewer.as_deref()))
        .collect();
    assert_eq!(
        viewers,
        vec![
            (5, false, Some("alice")),
            (5, true, Some("alice")),
            (0, false, Some("alice")),
            (6, false, Some("")),
        ]
    );
}
