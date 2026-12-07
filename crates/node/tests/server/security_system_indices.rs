//! docs/specs/security-parity slice 4: a user that is not `all_access` cannot
//! name a system index, whatever its grants.

use crate::boot_security_dls::{USER, admin, node_with, send};
use oss_testkit::TempDir;

const READER: &str = r#"{"cluster_permissions":["indices:data/read/msearch"],
    "index_permissions":[{"index_patterns":["*"],"allowed_actions":["read"]}]}"#;

#[test]
fn a_read_everything_user_cannot_name_a_system_index() {
    let dir = TempDir::new("system-indices");
    let n = node_with(&dir, READER);
    assert_eq!(
        admin(&n, "PUT", "/.opendistro-alerting-config", Some("{}")).0,
        200
    );
    assert_eq!(
        admin(
            &n,
            "PUT",
            "/.opendistro-alerting-config/_doc/1?refresh=true",
            Some(r#"{"a":1}"#)
        )
        .0,
        201
    );
    let ok = send(&n, USER, "POST", "/docs/_search", Some("{}"));
    assert_eq!(ok.0, 200, "{ok:?}");
    for (method, path, body) in [
        ("POST", "/.opendistro-alerting-config/_search", Some("{}")),
        ("GET", "/.opendistro-alerting-config/_doc/1", None),
    ] {
        let r = send(&n, USER, method, path, body);
        assert_eq!(r.0, 403, "{path}: {r:?}");
        assert!(!r.1.contains(r#""a":1"#), "{r:?}");
    }
    // An `_msearch` item naming one is refused on its own.
    let multi = "{\"index\":\".opendistro-alerting-config\"}\n{}\n{\"index\":\"docs\"}\n{}\n";
    let r = send(&n, USER, "POST", "/_msearch", Some(multi));
    let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
    assert_eq!(v["responses"][0]["status"], 403, "{r:?}");
    assert_eq!(v["responses"][1]["status"], 200, "{r:?}");
    // The administrator still reads it.
    let admin_read = admin(&n, "GET", "/.opendistro-alerting-config/_doc/1", None);
    assert_eq!(admin_read.0, 200, "{admin_read:?}");
}
