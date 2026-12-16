use super::*;

// docs/specs/security-parity AC-85
#[test]
fn the_kerberos_settings_take_what_they_can_hold() {
    use crate::security_runtime::{KERBEROS_PRINCIPALS, KERBEROS_SKEW, kerberos_skew};
    for (text, secs) in [("30s", Some(30)), ("5m", Some(300)), ("1h", Some(3600))] {
        assert_eq!(kerberos_skew(text), secs, "{text}");
    }
    for bad in ["0s", "2h", "300", "m", "-5m", "1.5m", "99999999m", ""] {
        assert_eq!(kerberos_skew(bad), None, "{bad}");
        assert!(setting_refusal(KERBEROS_SKEW, bad).is_some(), "{bad}");
    }
    assert_eq!(setting_refusal(KERBEROS_SKEW, "5m"), None);
    assert_eq!(
        setting_refusal(
            KERBEROS_PRINCIPALS,
            "HTTP/a.example.com, HTTP/b@EXAMPLE.COM"
        ),
        None
    );
    let many = vec!["HTTP/x"; 17].join(",");
    let long = "a".repeat(256);
    assert_eq!(
        setting_refusal(KERBEROS_PRINCIPALS, ""),
        None,
        "an empty list turns it off"
    );
    for bad in ["HTTP/a b", "a,,b", many.as_str(), long.as_str()] {
        assert!(setting_refusal(KERBEROS_PRINCIPALS, bad).is_some(), "{bad}");
    }
    assert_eq!(
        crate::cluster_plugin_keys::refusal(KERBEROS_SKEW, Some("9h")),
        setting_refusal(KERBEROS_SKEW, "9h"),
        "the cluster settings route asks the same"
    );
}
