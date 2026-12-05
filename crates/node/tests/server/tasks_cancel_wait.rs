//! docs/specs/node-tasks AC-14: a cancel that waits for the task to end.

// ARITH: durations in a test; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

use std::time::Duration;

use super::by_query_rig::{call, rig};
use super::tasks_route::{hold_hits, reindex, task_id};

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
    r.matches.wait_until_held();
    let cancel = |query: &str| call(&r, "POST", &format!("/_tasks/{id}/_cancel{query}"), None);
    // The task is held at the gate, so it has not ended: the wait runs out.
    let waited = cancel("?wait_for_completion=true&timeout=300ms");
    assert_eq!(waited.status, 504, "{}", waited.text());
    assert!(
        waited.text().contains("timeout_exception"),
        "{}",
        waited.text()
    );
    // Opened part way through, the wait answers with the cancelled task once it has ended.
    let answer = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            r.matches.open();
        });
        cancel("?wait_for_completion=true&timeout=20s&reason=test")
    });
    assert_eq!(answer.status, 200, "{}", answer.text());
    assert!(answer.text().contains(&id), "{}", answer.text());
    let done = call(&r, "GET", &format!("/_tasks/{id}"), None);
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
