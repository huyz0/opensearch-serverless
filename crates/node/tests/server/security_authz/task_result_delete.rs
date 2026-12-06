use super::*;

#[test]
fn task_delete_uses_the_tasks_delete_action() {
    let granted = node_with(r#"{"cluster_permissions":["cluster:admin/tasks/delete"]}"#);
    let denied = node_with(r#"{"cluster_permissions":["cluster:monitor/tasks/get"]}"#);
    let path = "/_tasks/absent:23";
    let found = send(&granted, USER, "DELETE", path, None);
    assert_eq!(found.0, 404, "{found:?}");
    let refused = send(&denied, USER, "DELETE", path, None);
    assert_eq!(refused.0, 403, "{refused:?}");
    assert!(
        refused.1.contains("cluster:admin/tasks/delete"),
        "{refused:?}"
    );
    assert_eq!(send(&granted, USER, "GET", path, None).0, 403);
}
