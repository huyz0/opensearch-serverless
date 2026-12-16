//! docs/specs/security-parity slice 4: with `do_not_fail_on_forbidden`, a
//! `_search` or `_count` over a list reads the names the caller may read.

use crate::boot_security_dls::{OWNED, USER, admin, node_with, send, total};
use oss_testkit::TempDir;

const API: &str = "/_plugins/_security/api";
const BASIC_ON: &str = r#"{"dynamic":{"do_not_fail_on_forbidden":true,"authc":{"basic_internal_auth_domain":{"http_authenticator":{"type":"basic","challenge":true},"authentication_backend":{"type":"intern"},"http_enabled":true,"order":4}}}}"#;

#[test]
fn a_search_and_a_count_over_a_list_drop_forbidden_names_only_when_configured() {
    let dir = TempDir::new("dnff-lists");
    let n = node_with(&dir, OWNED);
    let body = Some(r#"{"track_total_hits":true}"#);
    let before = send(&n, USER, "POST", "/docs,.opendistro_security/_search", body);
    assert_eq!(before.0, 403, "{before:?}");
    let allow = admin(
        &n,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"plugins.security.restapi.allow_securityconfig_modification":true}}"#,
        ),
    );
    assert_eq!(allow.0, 200, "{allow:?}");
    let saved = admin(
        &n,
        "PUT",
        &format!("{API}/securityconfig/config"),
        Some(BASIC_ON),
    );
    assert_eq!(saved.0, 200, "{saved:?}");
    // The system index and a name with no grant are dropped; docs keeps its DLS query.
    for target in ["/docs,.opendistro_security/_search", "/docs,secret/_search"] {
        let after = send(&n, USER, "POST", target, body);
        assert_eq!(after.0, 200, "{target}: {after:?}");
        assert_eq!(total(&after.1), 2, "{target}: {after:?}");
    }
    let count = send(&n, USER, "POST", "/docs,secret/_count", None);
    assert_eq!(count.0, 200, "{count:?}");
    assert!(count.1.contains(r#""count":2"#), "{count:?}");
    // Nothing left to read is still refused.
    let none = send(
        &n,
        USER,
        "POST",
        "/secret,.opendistro_security/_search",
        body,
    );
    assert_eq!(none.0, 403, "{none:?}");
}
