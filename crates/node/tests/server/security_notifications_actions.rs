//! docs/specs/security-parity slice 4: the notifications routes take the stock
//! plugin's cluster actions, so a role holding one reaches only its routes.

use crate::boot_security_dls::{USER, admin, node_with, send};
use oss_testkit::TempDir;

const ROLE: &str = r#"{"cluster_permissions":["cluster:admin/opensearch/notifications/configs/get","cluster:admin/opensearch/notifications/features"]}"#;

#[test]
fn a_notifications_action_opens_only_its_own_routes() {
    let dir = TempDir::new("notif-actions");
    let n = node_with(&dir, ROLE);
    for target in [
        "/_plugins/_notifications/configs",
        "/_plugins/_notifications/configs/x",
        "/_plugins/_notifications/features",
    ] {
        let r = send(&n, USER, "GET", target, None);
        assert_ne!(r.0, 403, "{target}: {r:?}");
        assert_ne!(r.0, 401, "{target}: {r:?}");
    }
    for (method, target) in [
        ("POST", "/_plugins/_notifications/configs"),
        ("PUT", "/_plugins/_notifications/configs/x"),
        ("DELETE", "/_plugins/_notifications/configs/x"),
        ("GET", "/_plugins/_notifications/channels"),
        ("GET", "/_plugins/_notifications/feature/test/x"),
    ] {
        let r = send(&n, USER, method, target, Some("{}"));
        assert_eq!(r.0, 403, "{method} {target}: {r:?}");
    }
    let all = admin(&n, "GET", "/_plugins/_notifications/configs", None);
    assert_ne!(all.0, 403, "{all:?}");
}
