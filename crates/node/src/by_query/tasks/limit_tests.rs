//! One user's share of the running by-query slots.

use std::sync::{Mutex, PoisonError};

use super::limit::DEFAULT_PER_OWNER;
use super::*;
use oss_mem::BudgetConfig;

/// The cap is one process-wide value, so the tests that change it take turns.
static CAP: Mutex<()> = Mutex::new(());

fn tasks() -> Tasks {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 32 << 20)
        .expect("fits");
    Tasks::new("n1", &MemoryBudget::new(&config), 1_000)
}

// docs/specs/job-framework slice 10
#[test]
fn one_user_cannot_hold_more_than_the_cap_and_others_still_start() {
    let _turn = CAP.lock().unwrap_or_else(PoisonError::into_inner);
    set_per_owner_max(3);
    let t = tasks();
    let ids: Vec<u64> = (0..3)
        .map(|_| t.start_owned("a", "d", "alice", 0).expect("room").0)
        .collect();
    let refused = t
        .start_owned("a", "d", "alice", 0)
        .expect_err("over the cap");
    assert_eq!(refused.status(), 429);
    // Another user, an unowned task and a scheduled run are not counted against her.
    t.start_owned("a", "d", "bob", 0).expect("bob has room");
    t.start("a", "d", 0).expect("an unowned task has room");
    // Finishing one frees a place.
    t.finish(ids[0], Ok("{}".into()), 1);
    t.start_owned("a", "d", "alice", 2)
        .expect("a place is free");
    set_per_owner_max(DEFAULT_PER_OWNER);
}

// docs/specs/job-framework slice 10
#[test]
fn with_security_off_every_caller_shares_the_node_bound_and_none_is_capped() {
    let _turn = CAP.lock().unwrap_or_else(PoisonError::into_inner);
    set_per_owner_max(2);
    let t = tasks();
    for _ in 0..5 {
        t.start_owned("a", "d", "", 0)
            .expect("an empty owner is not capped");
    }
    set_per_owner_max(DEFAULT_PER_OWNER);
}
