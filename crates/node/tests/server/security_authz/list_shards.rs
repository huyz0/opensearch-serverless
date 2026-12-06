use super::*;

#[test]
fn list_shards_and_discovery_require_all_access() {
    let r = node_with(LOGS_RW);
    for path in ["/_list", "/_list/shards", "/_list/shards/payroll"] {
        let denied = send(&r, USER, "GET", path, None);
        assert_eq!(denied.0, 403, "{path}: {denied:?}");
        let allowed = send(&r, ADMIN, "GET", path, None);
        assert_eq!(allowed.0, 200, "{path}: {allowed:?}");
    }
}
