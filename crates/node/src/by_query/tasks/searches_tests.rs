//! The running searches among the registry's tasks (`docs/specs/search-tasks`).

use super::*;
use crate::search::insights_live::{LiveTable, Start};
use crate::search::stop::Control;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};

fn tasks_with(table: &Arc<LiveTable>) -> Tasks {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, 32 << 20)
        .expect("fits");
    let t = Tasks::new("n1", &MemoryBudget::new(&config), 1_000);
    t.set_searches(Arc::clone(table) as _);
    t
}

fn search(
    table: &Arc<LiveTable>,
    owner: &str,
    opaque: &str,
) -> (crate::search::insights_live::Running, Arc<Control>) {
    let control = Control::new();
    let c = Arc::clone(&control);
    let owner = owner.to_owned();
    let opaque = opaque.to_owned();
    let guard = table.begin(10, move || Start {
        indices: "logs".to_owned(),
        opaque_id: opaque,
        owner: Some(owner),
        control: Some(c),
        ..Start::default()
    });
    (guard, control)
}

fn number_of(table: &Arc<LiveTable>, viewer: &str) -> u64 {
    use crate::search_task::SearchTasks;
    table.running(Some(viewer))[0].number
}

// docs/specs/search-tasks AC-1, AC-4
#[test]
fn a_running_search_is_listed_read_and_gone_when_it_ends() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (guard, _control) = search(&table, "amy", "dash-1");
    let id = number_of(&table, "amy");
    let listing = t.listing_as(Some("indices:data/read/search*"), false, Some("amy"), 5_000);
    let v: serde_json::Value = serde_json::from_str(&listing).expect("json");
    let task = &v["nodes"]["n1"]["tasks"][format!("n1:{id}")];
    assert_eq!(task["action"], "indices:data/read/search", "{listing}");
    assert_eq!(task["cancellable"], true);
    assert_eq!(task["cancelled"], false);
    assert_eq!(task["headers"]["X-Opaque-Id"], "dash-1");
    assert_eq!(task["id"], id);
    // Another action filter leaves it out.
    let none = t.listing_as(Some("indices:data/write/*"), false, Some("amy"), 5_000);
    assert!(!none.contains(&format!("n1:{id}")), "{none}");
    let read = t.get_as(id, Some("amy"), 5_000).expect("read");
    assert!(read.contains(r#""completed":false"#), "{read}");
    drop(guard);
    assert!(
        !t.listing_as(None, false, Some("amy"), 5_000)
            .contains(&format!("n1:{id}"))
    );
    assert_eq!(
        t.get_as(id, Some("amy"), 5_000).expect_err("gone").status(),
        404
    );
}

// docs/specs/search-tasks AC-4
#[test]
fn a_search_number_never_equals_a_by_query_number() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (_guard, _control) = search(&table, "amy", "");
    let (by_query, _) = t
        .start("indices:data/write/delete/byquery", "d", 2_000)
        .expect("room");
    assert!(by_query < 1 << 52);
    assert!(number_of(&table, "amy") > by_query);
}

// docs/specs/search-tasks AC-2
#[test]
fn a_cancel_by_id_cancels_the_search_once_for_its_owner() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (_guard, control) = search(&table, "amy", "");
    let id = number_of(&table, "amy");
    let denied = t.cancel_as(id, Some("bob"), 6_000).expect_err("not bob's");
    assert_eq!(denied.status(), 404);
    assert!(!control.is_cancelled());
    let said = t.cancel_as(id, Some("amy"), 6_000).expect("cancelled");
    assert!(control.is_cancelled());
    assert!(
        said.contains(r#""cancelled":true"#) && said.contains(r#""cancellation_time_millis":6000"#),
        "{said}"
    );
    let again = t.cancel_as(id, Some("amy"), 9_000).expect("again");
    assert!(
        again.contains(r#""cancellation_time_millis":6000"#),
        "the first time stays: {again}"
    );
    let listed = t.listing_as(None, false, Some("amy"), 9_000);
    assert!(listed.contains(r#""cancelled":true"#), "{listed}");
}

// docs/specs/search-tasks AC-3
#[test]
fn a_cancel_by_action_takes_every_search_of_the_caller_and_nothing_else() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (_a, one) = search(&table, "amy", "");
    let (_b, two) = search(&table, "amy", "");
    let (_c, theirs) = search(&table, "bob", "");
    let (task, flag) = t
        .start_owned("indices:data/write/delete/byquery", "d", "amy", 2_000)
        .expect("room");
    let receipt = t
        .cancel_matching(None, Some("indices:data/read/*"), Some("amy"), false, 7_000)
        .expect("cancelled");
    assert!(one.is_cancelled() && two.is_cancelled());
    assert!(!theirs.is_cancelled(), "bob's is not amy's to cancel");
    assert!(
        !flag.load(std::sync::atomic::Ordering::Relaxed),
        "another action stays"
    );
    assert_eq!(receipt.ids.len(), 2, "{:?}", receipt.ids);
    assert!(!receipt.ids.contains(&task));
    assert!(
        receipt.body.matches("indices:data/read/search").count() == 2,
        "{}",
        receipt.body
    );
    // Waiting reads the table: it is over once the searches end.
    let wait = || {
        t.wait_for_cancelled(
            &receipt.ids,
            Some("amy"),
            std::time::Duration::from_millis(100),
        )
    };
    assert!(wait().is_err(), "still running");
    drop((_a, _b));
    wait().expect("ended");
}

#[test]
fn a_cancel_that_names_a_search_by_number_and_the_wrong_action_is_refused() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (_guard, control) = search(&table, "amy", "");
    let id = i64::try_from(number_of(&table, "amy")).unwrap();
    let wrong = t
        .cancel_matching(
            Some(id),
            Some("indices:data/write/*"),
            Some("amy"),
            false,
            1,
        )
        .err()
        .expect("refused");
    assert_eq!(wrong.status(), 400);
    assert!(!control.is_cancelled());
    let missing = t
        .cancel_matching(Some(id + 1), None, Some("amy"), false, 1)
        .err()
        .expect("none");
    assert_eq!(missing.status(), 404);
    t.cancel_matching(Some(id), None, Some("amy"), false, 1)
        .expect("cancels");
    assert!(control.is_cancelled());
}

// docs/specs/search-tasks AC-5
#[test]
fn a_listing_names_only_the_searches_the_viewer_may_see() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let (_a, _) = search(&table, "amy", "");
    let id = number_of(&table, "amy");
    for viewer in [Some("bob"), None] {
        let listing = t.listing_as(None, false, viewer, 1);
        assert!(
            !listing.contains(&format!("n1:{id}")),
            "{viewer:?}: {listing}"
        );
    }
}

// docs/specs/search-tasks AC-3: more searches than a reply can name are all cancelled and the rest counted.
#[test]
fn a_cancel_of_more_searches_than_the_reply_names_cancels_them_all() {
    let table = LiveTable::new();
    let t = tasks_with(&table);
    let mut held = Vec::new();
    for _ in 0..300 {
        let control = Control::new();
        let c = Arc::clone(&control);
        let guard = table.begin(1_000, move || Start {
            indices: "logs".to_owned(),
            owner: Some("amy".to_owned()),
            control: Some(c),
            ..Start::default()
        });
        held.push((guard, control));
    }
    let receipt = t
        .cancel_matching(None, Some("indices:data/read/*"), Some("amy"), false, 1)
        .expect("not refused");
    assert!(held.iter().all(|(_, c)| c.is_cancelled()));
    assert_eq!(receipt.ids.len(), 300);
    assert!(
        receipt.body.contains(r#""x_serverless_omitted_tasks":44"#),
        "{}",
        &receipt.body[receipt.body.len() - 80..]
    );
    serde_json::from_str::<serde_json::Value>(&receipt.body).expect("valid json");
}
