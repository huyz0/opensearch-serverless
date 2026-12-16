//! docs/specs/node-tasks AC-15: `group_by` on the task listing.

use super::by_query_rig::{call, rig};
use super::tasks_route::{hold_hits, reindex, task_id};

// docs/specs/node-tasks AC-15: the listing is grouped by node, flat, or by parent.
#[test]
fn a_listing_groups_by_nodes_by_default_flat_for_none_and_by_task_for_parents() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    let get = |query: &str| call(&r, "GET", &format!("/_tasks{query}"), None);
    let nodes = get("?group_by=nodes");
    assert_eq!(nodes.status, 200, "{}", nodes.text());
    // Two reads of a running task differ in `running_time_in_nanos`, a live clock; the rest is equal.
    let steady = |text: String| {
        let mut body: serde_json::Value = serde_json::from_str(&text).unwrap();
        for node in body["nodes"].as_object_mut().expect("nodes").values_mut() {
            for task in node["tasks"].as_object_mut().expect("tasks").values_mut() {
                assert!(task["running_time_in_nanos"].is_number(), "{task}");
                task.as_object_mut()
                    .unwrap()
                    .remove("running_time_in_nanos");
            }
        }
        body
    };
    assert_eq!(steady(nodes.text()), steady(get("").text()));
    assert!(nodes.text().contains(r#""nodes""#), "{}", nodes.text());
    let none: serde_json::Value = serde_json::from_str(&get("?group_by=none").text()).unwrap();
    let flat = none["tasks"].as_array().expect("a list of tasks");
    assert_eq!(flat.len(), 1, "{none}");
    assert_eq!(
        format!("{}:{}", flat[0]["node"].as_str().unwrap(), flat[0]["id"]),
        id
    );
    let parents: serde_json::Value =
        serde_json::from_str(&get("?group_by=parents").text()).unwrap();
    assert_eq!(
        parents["tasks"][&id]["action"], "indices:data/write/reindex",
        "{parents}"
    );
    let other = get("?group_by=cats");
    assert_eq!(other.status, 400, "{}", other.text());
    assert!(other.text().contains("cats"), "{}", other.text());
}
