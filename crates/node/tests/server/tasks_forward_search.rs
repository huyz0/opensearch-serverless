//! docs/specs/search-tasks AC-6: a peer's running search is listed by
//! `nodes=_all`, read by its id and cancelled through the node that holds it.

use std::sync::Arc;

use oss_node::search::insights_live::{LiveTable, Start};
use oss_node::search::stop::Control;
use oss_node::search_task::SearchTasks;

use super::by_query_rig::{call, rig_as};
use super::tasks_forward::{asker_for, door};

#[test]
fn a_peers_search_is_listed_read_and_cancelled_through_its_node() {
    let owner = rig_as("owner");
    let table = LiveTable::new();
    owner.tasks.set_searches(Arc::clone(&table) as _);
    let door = door(&owner);
    let asker = asker_for(Some(&door));
    let control = Control::new();
    let c = Arc::clone(&control);
    let _running = table.begin(10, move || Start {
        indices: "logs".to_owned(),
        opaque_id: "far".to_owned(),
        owner: Some(String::new()),
        control: Some(c),
        ..Start::default()
    });
    let number = table.running(Some(""))[0].number;
    let id = format!("owner:{number}");

    let listing = call(&asker, "GET", "/_tasks?nodes=_all", None);
    assert_eq!(listing.status, 200, "{}", listing.text());
    assert!(listing.text().contains(&id), "{}", listing.text());
    assert!(
        listing.text().contains("indices:data/read/search"),
        "{}",
        listing.text()
    );

    let read = call(&asker, "GET", &format!("/_tasks/{id}"), None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text().contains(r#""completed":false"#),
        "{}",
        read.text()
    );

    assert!(!control.is_cancelled());
    let cancel = call(&asker, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    assert!(control.is_cancelled(), "the owner's search was cancelled");
    assert!(
        cancel.text().contains(r#""cancelled":true"#),
        "{}",
        cancel.text()
    );
}
