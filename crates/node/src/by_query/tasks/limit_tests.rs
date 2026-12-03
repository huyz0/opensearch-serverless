//! One user's share of the running by-query slots.

use super::*;
use oss_mem::BudgetConfig;

fn tasks() -> Tasks {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 32 << 20)
        .expect("fits");
    Tasks::new("n1", &MemoryBudget::new(&config), 1_000)
}

// docs/specs/job-framework slice 10
#[test]
fn one_user_cannot_hold_more_than_the_cap_and_others_still_start() {
    let t = tasks();
    t.set_per_owner_max(3);
    let ids: Vec<u64> = (0..3)
        .map(|_| t.start_owned("a", "d", "alice", 0).expect("room").0)
        .collect();
    let refused = t
        .start_owned("a", "d", "alice", 0)
        .expect_err("over the cap");
    assert_eq!(refused.status(), 429);
    let exception = refused.as_exception().expect("a typed rejection");
    assert_eq!(exception.kind(), "es_rejected_execution_exception");
    assert!(
        exception.reason().contains("per_owner.max"),
        "the refusal names the setting: {}",
        exception.reason()
    );
    t.start_owned("a", "d", "bob", 0).expect("bob has room");
    t.start("a", "d", 0).expect("an unowned task has room");
    t.finish(ids[0], Ok("{}".into()), 1);
    t.start_owned("a", "d", "alice", 2)
        .expect("a place is free");
}

// docs/specs/job-framework slice 10
#[test]
fn scheduled_runs_and_an_empty_owner_do_not_count_against_the_cap() {
    let t = tasks();
    t.set_per_owner_max(2);
    for _ in 0..3 {
        t.start_scheduled("cluster:search/job", "d", Some("alice"), 0)
            .expect("a scheduled run is not counted");
    }
    t.start_owned("a", "d", "alice", 0).expect("alice has room");
    for _ in 0..5 {
        t.start_owned("a", "d", "", 0)
            .expect("an empty owner is not capped");
    }
}

// docs/specs/job-framework slice 10
#[test]
fn the_cap_is_at_least_one_and_32_is_no_cap() {
    let t = tasks();
    t.set_per_owner_max(0);
    t.start_owned("a", "d", "alice", 0).expect("one is allowed");
    assert_eq!(
        t.start_owned("a", "d", "alice", 0)
            .expect_err("a cap of zero is one")
            .status(),
        429
    );
    let t = tasks();
    t.set_per_owner_max(MAX_RUNNING);
    for _ in 0..MAX_RUNNING {
        t.start_owned("a", "d", "alice", 0).expect("up to the node");
    }
    assert!(t.start_owned("a", "d", "alice", 0).is_err());
}
