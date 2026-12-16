//! Compliance events for the security configuration and the node's own
//! configuration (docs/specs/security-parity/SPEC.md, slice 17).

use std::time::{Duration, Instant};

use crate::security_stored_config::{ADMIN, Rig, call, rig};

fn log(r: &Rig) -> String {
    String::from_utf8_lossy(&r.lines.lock().expect("lock")).into_owned()
}

fn wait_for(r: &Rig, needle: &str, times: usize) -> String {
    let until = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    loop {
        let text = log(r);
        if text.matches(needle).count() >= times || Instant::now() > until {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn lines<'a>(text: &'a str, category: &str) -> Vec<&'a str> {
    let tag = format!(r#""audit_category":"{category}""#);
    text.lines().filter(|l| l.contains(&tag)).collect()
}

// docs/specs/security-parity AC-88
#[test]
fn the_security_api_raises_internal_config_reads_and_writes() {
    let r = rig();
    // Before compliance is on nothing is raised.
    assert_eq!(call(&r, ADMIN, "GET", "/roles", None).0, 200);
    let on = call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true,"compliance":{"write_ignore_users":["nobody"]}}"#),
    );
    assert_eq!(on.0, 200, "{}", on.1);
    assert_eq!(call(&r, ADMIN, "GET", "/roles", None).0, 200);
    assert_eq!(call(&r, ADMIN, "GET", "/roles/missing_role", None).0, 404);
    assert_eq!(call(&r, "nobody:wrong", "GET", "/roles", None).0, 401);
    let put = call(
        &r,
        ADMIN,
        "PUT",
        "/internalusers/carol",
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
    let text = wait_for(&r, "COMPLIANCE_INTERNAL_CONFIG_WRITE", 2);
    let reads = lines(&text, "COMPLIANCE_INTERNAL_CONFIG_READ");
    assert_eq!(reads.len(), 1, "one answered 2xx read: {text}");
    assert!(
        reads[0].contains(r#""audit_request_effective_user":"admin""#)
            && reads[0].contains(r#""audit_trace_indices":[".opendistro_security"]"#)
            && reads[0].contains(r#""audit_trace_doc_id":"roles""#),
        "{}",
        reads[0]
    );
    let writes = lines(&text, "COMPLIANCE_INTERNAL_CONFIG_WRITE");
    let ids: Vec<bool> = ["\"audit\"", "\"internalusers\""]
        .iter()
        .map(|id| {
            writes
                .iter()
                .any(|w| w.contains(&format!("\"audit_trace_doc_id\":{id}")))
        })
        .collect();
    assert_eq!(
        ids,
        [true, true],
        "the audit change and the user write: {text}"
    );
    assert!(
        lines(&text, "COMPLIANCE_EXTERNAL_CONFIG").is_empty(),
        "{text}"
    );

    // Switching internal_config off stops them.
    let off = call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true,"compliance":{"internal_config":false}}"#),
    );
    assert_eq!(off.0, 200);
    let before = lines(&log(&r), "COMPLIANCE_INTERNAL_CONFIG_READ").len();
    assert_eq!(call(&r, ADMIN, "GET", "/roles", None).0, 200);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        lines(&log(&r), "COMPLIANCE_INTERNAL_CONFIG_READ").len(),
        before
    );
}

// docs/specs/security-parity AC-88
#[test]
fn external_config_is_raised_once_without_the_environment() {
    let r = rig();
    let on = call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true,"compliance":{"external_config":true}}"#),
    );
    assert_eq!(on.0, 200, "{}", on.1);
    assert_eq!(call(&r, ADMIN, "GET", "/roles", None).0, 200);
    let text = wait_for(&r, "COMPLIANCE_EXTERNAL_CONFIG", 1);
    let external = lines(&text, "COMPLIANCE_EXTERNAL_CONFIG");
    assert_eq!(external.len(), 1, "{text}");
    assert!(
        external[0].contains(r#""audit_node_name":"rig-node""#),
        "{}",
        external[0]
    );
    assert!(
        external[0].contains(r#"\"audit.index\":false"#),
        "{}",
        external[0]
    );
    assert!(!external[0].contains("OSS_"), "{}", external[0]);
    assert!(!external[0].contains("http"), "no address: {}", external[0]);
}
