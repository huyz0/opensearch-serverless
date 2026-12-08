//! docs/specs/node-tasks AC-14: a cancel that waits for the task to end.

// ARITH: durations in a test; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

use std::time::{Duration, Instant};

use serde_json::Value;

use super::by_query_rig::{Rig, call, rig};
use super::tasks_route::{hold_hits, reindex, task_id};

fn wait_for_task(r: &Rig, id: &str, expected: impl Fn(u16, &Value) -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = call(r, "GET", &format!("/_tasks/{id}"), None);
        let body: Value = serde_json::from_str(&reply.text()).expect("task response");
        if expected(reply.status, &body) {
            return;
        }
        assert!(
            Instant::now() < until,
            "task did not reach its expected state: {}",
            reply.text()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn finished(r: &Rig, id: &str) {
    wait_for_task(r, id, |status, body| {
        status == 404 || (status == 200 && body["completed"] == true)
    });
}

// docs/specs/node-tasks AC-14: a cancel can wait for the task to end.
#[test]
fn a_cancel_that_waits_answers_once_the_task_has_ended_and_times_out_while_it_runs() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    assert!(
        r.matches.wait_until_entered(Duration::from_secs(5)),
        "the task must be inside the closed match gate before cancellation"
    );
    let cancel =
        |id: &str, query: &str| call(&r, "POST", &format!("/_tasks/{id}/_cancel{query}"), None);
    // The task is held at the gate, so it has not ended: the wait runs out.
    let waited = cancel(&id, "?wait_for_completion=true&timeout=300ms");
    assert_eq!(waited.status, 504, "{}", waited.text());
    assert!(
        waited.text().contains("timeout_exception"),
        "{}",
        waited.text()
    );
    r.matches.open();
    finished(&r, &id);
    // A fresh task lets its cancellation acknowledge the concurrent waiting request.
    hold_hits(&r);
    r.matches.close();
    let waiting = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    assert!(
        r.matches.wait_until_entered(Duration::from_secs(5)),
        "the fresh task must enter the closed gate"
    );
    let answer = std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            cancel(
                &waiting,
                "?wait_for_completion=true&timeout=20s&reason=test",
            )
        });
        wait_for_task(&r, &waiting, |status, body| {
            status == 200 && body["completed"] == false && body["task"]["cancelled"] == true
        });
        r.matches.open();
        request.join().expect("waiting cancel")
    });
    assert_eq!(answer.status, 200, "{}", answer.text());
    assert!(answer.text().contains(&waiting), "{}", answer.text());
    assert!(
        answer.text().contains(r#""cancelled":true"#),
        "{}",
        answer.text()
    );
    let done = call(&r, "GET", &format!("/_tasks/{waiting}"), None);
    assert!(
        done.status == 404 || done.text().starts_with(r#"{"completed":true"#),
        "{}",
        done.text()
    );
    // Without a wait, `false` and a reason change nothing.
    hold_hits(&r);
    r.matches.close();
    let second = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    let plain = call(
        &r,
        "POST",
        &format!("/_tasks/{second}/_cancel?wait_for_completion=false&reason=x"),
        None,
    );
    assert_eq!(plain.status, 200, "{}", plain.text());
    r.matches.open();
    assert_eq!(
        call(
            &r,
            "POST",
            &format!("/_tasks/{second}/_cancel?wait_for_completion=maybe"),
            None
        )
        .status,
        400
    );
}
