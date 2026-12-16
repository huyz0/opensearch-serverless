//! docs/specs/node-reindex AC-7: a cancel ends a reindex that is waiting out
//! the backoff of its retries.

// ARITH: durations in a test; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

use std::time::{Duration, Instant};

use oss_coordinator::docs::by_query::Hit;
use oss_node::by_query::ReindexSettings;

use super::by_query_rig::{call, put, rig_reindex};
use super::tasks_route::{reindex, task_id};

// docs/specs/node-reindex AC-7
#[test]
fn a_cancel_ends_a_reindex_waiting_to_retry_a_refused_bulk() {
    // The limiter's one slot is held for good, so every write is refused and
    // the reindex backs off for a minute before its first retry.
    let limiter = oss_writer::admission::WriteLimiter::new(60_000, 600_000, 1, 1);
    let r = rig_reindex(
        ReindexSettings {
            bulk_docs: 50,
            max_retries: 11,
            backoff_millis: 60_000,
            ..ReindexSettings::default()
        },
        Some(limiter.clone()),
    );
    let hits: Vec<Hit> = (0..5).map(|i| put(&r, &format!("d{i}"))).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let _held = limiter.admit(0).expect("the one slot");
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    // Let the first write be refused and the backoff begin.
    std::thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    let reply = call(
        &r,
        "POST",
        &format!("/_tasks/{id}/_cancel?wait_for_completion=true&timeout=20s"),
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the cancel took {:?}: the reindex slept through its backoff",
        started.elapsed()
    );
}
