//! The registry's bounds, with the clock passed in.

use super::*;
use crate::forward::ForwardError;
use oss_mem::BudgetConfig;
use oss_transport::actions::tasks::{TaskRequest, TaskResponse};

fn budget(request_bodies: usize) -> MemoryBudget {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, request_bodies)
        .expect("fits");
    MemoryBudget::new(&config)
}

fn tasks() -> Tasks {
    Tasks::new("n1", &budget(32 << 20), 1_000)
}

fn status(e: &RestError) -> u16 {
    e.status()
}

// docs/specs/node-tasks AC-5
#[test]
fn the_running_and_kept_bounds_hold() {
    let t = tasks();
    let ids: Vec<u64> = (0..MAX_RUNNING)
        .map(|_| t.start("a", "d", 0).expect("room").0)
        .collect();
    assert_eq!(status(&t.start("a", "d", 0).expect_err("full")), 429);
    for id in &ids {
        t.finish(*id, Ok("{}".into()), 1);
    }
    for _ in 0..(MAX_KEPT + 8) {
        let (id, _) = t.start("a", "d", 2).expect("room");
        t.finish(id, Ok("{}".into()), 2);
    }
    assert_eq!(t.get(ids[0], 3).expect_err("dropped").status(), 404);
    assert!(t.lock().kept.len() <= MAX_KEPT);
}

// docs/specs/node-tasks AC-5
#[test]
fn a_finished_task_expires_and_the_budget_bounds_a_start() {
    let t = tasks();
    let (id, _) = t.start("a", "d", 0).expect("room");
    t.finish(id, Ok("{}".into()), 10);
    assert!(t.get(id, 10 + TTL_MILLIS - 1).is_ok());
    assert_eq!(
        t.get(id, 10 + TTL_MILLIS).expect_err("expired").status(),
        404
    );
    let small = Tasks::new("n1", &budget(ENTRY_BYTES), 0);
    small.start("a", "d", 0).expect("one fits");
    assert_eq!(small.start("a", "d", 0).expect_err("no more").status(), 429);
}

// docs/specs/node-tasks AC-5
#[test]
fn an_entry_over_its_bound_drops_failures_and_truncates_text() {
    let big = format!(
        r#"{{"took":1,"total":1,"failures":["{}"]}}"#,
        "x".repeat(RESPONSE_MAX * 2)
    );
    assert_eq!(fit_response(big), r#"{"took":1,"total":1,"failures":[]}"#);
    let t = tasks();
    let (id, _) = t.start("a", &"é".repeat(TEXT_MAX), 0).expect("room");
    let body = t.get(id, 0).expect("kept");
    assert!(body.len() < TEXT_MAX * 2 + 400, "{}", body.len());
}

// docs/specs/node-tasks AC-6
#[test]
fn a_thread_that_ends_without_a_result_frees_its_slot() {
    let t = Arc::new(tasks());
    let (id, _) = t.start("a", "d", 0).expect("room");
    let slot = Slot::new(Arc::clone(&t), id, || 5);
    let ended = std::thread::spawn(move || {
        let _slot = slot;
        panic!("the walk panicked");
    })
    .join();
    assert!(ended.is_err());
    assert!(t.lock().running.is_empty());
    let body = t.get(id, 5).expect("kept");
    assert!(
        body.contains(r#""completed":true"#) && body.contains(r#""error":"#),
        "{body}"
    );
}

// docs/specs/node-tasks AC-6, AC-7
#[test]
fn ids_start_at_the_start_time_and_name_their_node() {
    let t = tasks();
    let (id, _) = t.start("a", "d", 0).expect("room");
    assert_eq!(id, 1_000);
    assert!(matches!(t.route("n1:1000"), Ok(Target::Local(1_000))));
    assert!(
        matches!(t.route("n2:1000"), Ok(Target::Remote { node, number: 1_000 }) if node == "n2")
    );
    assert_eq!(t.route("junk").err().expect("malformed").status(), 400);
    assert_eq!(t.route("n1:x").err().expect("malformed").status(), 400);
}

// docs/specs/node-tasks AC-2
#[test]
fn the_listing_has_running_tasks_only_and_filters_by_action() {
    let t = tasks();
    let (a, _) = t.start("indices:data/write/reindex", "r", 0).expect("room");
    let (b, _) = t
        .start("indices:data/write/delete/byquery", "d", 0)
        .expect("room");
    t.finish(b, Ok("{}".into()), 1);
    let all = t.running_json(None, 2);
    assert!(
        all.contains(&format!("n1:{a}")) && !all.contains(&format!("n1:{b}")),
        "{all}"
    );
    assert!(
        t.running_json(Some("indices:data/write/delete/*"), 2)
            .contains(r#""tasks":{}"#)
    );
    assert!(
        t.running_json(Some("indices:data/write/reindex"), 2)
            .contains(&format!("n1:{a}"))
    );
}

fn walk_of(visited: u64, changed: u64) -> oss_coordinator::docs::by_query::Walk {
    oss_coordinator::docs::by_query::Walk {
        visited,
        changed,
        noops: 1,
        conflicts: 2,
        aborted_on: None,
        conflict: None,
        batches: 3,
    }
}

// docs/specs/node-tasks AC-11
#[test]
fn a_running_task_shows_its_counts_so_far_and_a_listing_shows_them_only_when_detailed() {
    let t = tasks();
    let (id, _) = t
        .start("indices:data/write/delete/byquery", "d", 0)
        .expect("room");
    let (rid, _) = t.start("indices:data/write/reindex", "r", 0).expect("room");
    let (uid, _) = t
        .start("indices:data/write/update/byquery", "u", 0)
        .expect("room");
    t.progress_of(id)
        .expect("walk")
        .set(&walk_of(40, 30), (0, 0, 30));
    t.progress_of(rid)
        .expect("walk")
        .set(&walk_of(5, 4), (1, 3, 0));
    t.progress_of(uid)
        .expect("walk")
        .set(&walk_of(7, 6), (4, 0, 2));
    let read = t.get(id, 1).expect("read");
    assert!(
        read.contains(
            r#""status":{"total":40,"updated":0,"created":0,"deleted":30,"batches":3,"version_conflicts":2,"noops":1,"retries":{"bulk":0,"search":0},"throttled_millis":0,"requests_per_second":-1.0,"throttled_until_millis":0}"#
        ),
        "{read}"
    );
    assert!(
        t.get(rid, 1)
            .expect("read")
            .contains(r#""updated":1,"created":3,"deleted":0"#)
    );
    assert!(
        t.get(uid, 1)
            .expect("read")
            .contains(r#""updated":4,"created":0,"deleted":2"#)
    );
    // A listing and a cancel leave it out unless asked, as core's do.
    assert!(!t.running_json(None, 1).contains("status"));
    assert!(!t.cancel(id, 1).expect("cancel").contains(r#""status""#));
    assert!(t.listing(None, true, 1).contains(r#""total":40"#));
    assert!(t.list_all(None, true, None, 1).contains(r#""total":40"#));
    assert!(!t.list_all(None, false, None, 1).contains(r#""total":40"#));
    assert!(!t.listing(None, false, 1).contains(r#""total":40"#));
    // Once a cancel was asked for the status says so; once it ends the read
    // still shows the counts.
    assert!(
        t.get(id, 1)
            .expect("read")
            .contains(r#""canceled":"by user request""#)
    );
    t.finish(id, Ok("{}".into()), 2);
    let done = t.get(id, 3).expect("kept");
    assert!(
        done.contains(r#""completed":true"#) && done.contains(r#""total":40"#),
        "{done}"
    );
    // A scheduled run has no walk and shows no status.
    let (run, _) = t
        .start_scheduled("cluster:scheduled/x", "s", None, 0)
        .expect("room");
    assert!(
        !t.listing(Some("cluster:scheduled/*"), true, 1)
            .contains("status")
    );
    t.finish_scheduled(run);
}

/// Answers a node's description from a table.
struct Described;

impl TaskSend for Described {
    fn call(&self, _: &str, _: TaskRequest) -> Result<TaskResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }

    fn describe(&self, node_id: &str) -> Option<String> {
        (node_id == "n1").then(|| r#""name":"one","transport_address":"10.0.0.1:9300""#.to_owned())
    }
}

// docs/specs/node-tasks AC-12
#[test]
fn a_listing_and_a_cancel_describe_the_node_from_its_lease_or_fall_back_to_its_id() {
    let t = tasks();
    let (id, _) = t.start("a", "d", 0).expect("room");
    assert!(
        t.running_json(None, 1)
            .starts_with(r#"{"nodes":{"n1":{"name":"n1","tasks""#)
    );
    t.set_forward(Arc::new(Described));
    let listing = t.running_json(None, 1);
    assert!(
        listing.starts_with(
            r#"{"nodes":{"n1":{"name":"one","transport_address":"10.0.0.1:9300","tasks""#
        ),
        "{listing}"
    );
    let cancel = t.cancel(id, 1).expect("cancel");
    assert!(
        cancel.starts_with(
            r#"{"nodes":{"n1":{"name":"one","transport_address":"10.0.0.1:9300","tasks""#
        ),
        "{cancel}"
    );
}

// docs/specs/node-tasks AC-8
#[test]
fn the_compatibility_notes_record_each_difference() {
    let notes = include_str!("../../../../../docs/compatibility.md");
    for part in [
        "no blob request and no `.tasks` index",
        "lost at a restart",
        "forwarded to that node over the transport",
        "running tasks only",
        "carries core's `status`",
    ] {
        assert!(notes.contains(part), "{part}");
    }
}

// docs/specs/node-tasks AC-9
#[test]
fn a_call_answers_with_the_rest_status_and_body() {
    let t = tasks();
    let (id, _) = t.start("a", "d", 0).expect("room");
    let read = t.call(
        TaskRequest {
            cancel: false,
            number: id,
            actions: None,
            viewer: None,
        },
        1,
    );
    assert_eq!(read.status, 200);
    assert!(read.body.contains(r#""completed":false"#), "{}", read.body);
    let cancel = t.call(
        TaskRequest {
            cancel: true,
            number: id,
            actions: None,
            viewer: None,
        },
        1,
    );
    assert_eq!(cancel.status, 200);
    assert!(t.lock().running[0].cancel.load(Ordering::Relaxed));
    let missing = t.call(
        TaskRequest {
            cancel: false,
            number: 7,
            actions: None,
            viewer: None,
        },
        1,
    );
    assert_eq!(missing.status, 404);
    assert!(
        missing.body.contains("resource_not_found_exception"),
        "{}",
        missing.body
    );
}

// docs/specs/job-framework AC-10
#[test]
fn a_scheduled_run_is_listed_cancellable_uncounted_and_leaves_nothing() {
    use crate::job_loop::RunTasks;
    let t = Arc::new(tasks());
    // Fill the by-query bound: scheduled runs do not count against it.
    let ids: Vec<u64> = (0..MAX_RUNNING)
        .map(|_| t.start("a", "d", 0).expect("room").0)
        .collect();
    let run = t.begin("alerting", "alerting t1").expect("a scheduled run");
    assert!(t.start("a", "d", 0).is_err(), "by-query is still full");
    let listing = t.running_json(Some("cluster:scheduled/*"), 1);
    assert!(listing.contains("cluster:scheduled/alerting"), "{listing}");
    assert!(!run.cancelled());
    // A cancel by id sets the run's flag.
    let scheduled = t
        .lock()
        .running
        .iter()
        .find(|e| e.scheduled)
        .map(|e| e.id)
        .expect("listed");
    t.cancel(scheduled, 2).expect("cancel");
    assert!(run.cancelled());
    drop(run);
    assert!(!t.running_json(None, 3).contains("cluster:scheduled"));
    assert!(t.lock().kept.is_empty(), "a scheduled run keeps no result");
    for id in ids {
        t.finish(id, Ok("{}".into()), 4);
    }
}

// docs/specs/job-framework AC-23
#[test]
fn an_async_search_job_is_listed_as_a_search_task_and_a_task_cancel_stops_it() {
    use crate::jobs::{Failure, Jobs, Limits, State, Who};
    use std::time::Duration;
    let t = Arc::new(Tasks::new("n1", &budget(32 << 20), 1_000));
    let config = oss_mem::BudgetConfig::new(256 << 20)
        .with_pool(Pool::Extensions, 128 << 20)
        .expect("fits");
    let jobs = Jobs::new(
        "n1",
        &MemoryBudget::new(&config),
        Limits::default(),
        Arc::new(crate::by_query::now_millis),
    );
    jobs.set_run_tasks(Arc::new(Arc::clone(&t)), true);
    let who = Who {
        tenant: "t".into(),
        user: "u".into(),
    };
    let (num, _) = jobs
        .submit(
            &who,
            Box::new(|ctx| {
                while !ctx.should_stop() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(Failure::Stopped)
            }),
            None,
            true,
            String::new(),
            0,
        )
        .expect("room");
    let now = crate::by_query::now_millis();
    let mine = |actions| t.listing_as(actions, false, Some("u"), now);
    let listing = mine(Some("cluster:search/job"));
    assert!(listing.contains("cluster:search/job"), "{listing}");
    assert!(listing.contains(&jobs.id(num)), "{listing}");
    // The action filter keeps the search job apart from by-query tasks.
    assert!(!mine(Some("indices:*")).contains("search/job"));
    let id = t
        .lock()
        .running
        .iter()
        .find(|e| e.scheduled)
        .map(|e| e.id)
        .expect("listed");
    // Another user and a peer neither list, read nor cancel it.
    for viewer in [Some("v"), Some(""), None] {
        let other = t.listing_as(None, false, viewer, now);
        assert!(!other.contains("search/job"), "{viewer:?}: {other}");
        assert!(t.get_as(id, viewer, now).is_err(), "{viewer:?}");
        assert!(t.cancel_as(id, viewer, now).is_err(), "{viewer:?}");
    }
    assert!(t.cancel(id, now).is_err(), "an unscoped cancel is a peer's");
    assert!(mine(None).contains(r#""cancelled":false"#));
    t.cancel_as(id, Some("u"), now).expect("cancel");
    let view = jobs.get(&who, num, 5_000).expect("job");
    assert_eq!(view.state, State::Failed);
    assert_eq!(view.error.map(|e| e.0), Some("task_cancelled"));
    // Once the thread ends the task is gone.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while mine(None).contains("search/job") {
        assert!(std::time::Instant::now() < until, "the task never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}
