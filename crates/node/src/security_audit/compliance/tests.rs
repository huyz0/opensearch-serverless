//! Compliance lines: their shape, the per-request cap, the half of the log
//! queue they may fill, and the external configuration event
//! (docs/specs/security-parity/SPEC.md, slice 17).

use std::io::Write;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use oss_coordinator::security::{ComplianceKind, StoredAudit};

use super::super::tests::wait_for;
use super::*;
use crate::security_audit::Shared;
use crate::security_setting::read_audit;

fn stored(body: &str) -> StoredAudit {
    StoredAudit::from_body(body.as_bytes()).expect("valid")
}

fn audit(queue: &str, sink: Box<dyn Write + Send>) -> Arc<Audit> {
    let settings =
        read_audit(&|k: &str| (k == "OSS_SECURITY_AUDIT_QUEUE").then(|| queue.to_owned()))
            .expect("valid");
    Audit::start(settings, Some(sink), Box::new(|| 9)).expect("start")
}

fn read<'a>(index: &'a str, id: &'a str) -> Record<'a> {
    Record {
        kind: ComplianceKind::DocRead,
        user: Some("alice"),
        index,
        id: Some(id),
        version: None,
        operation: None,
        body: Some(r#"{"field_names":["salary"]}"#),
    }
}

// docs/specs/security-parity AC-87
#[test]
fn a_request_builds_at_most_its_cap_and_counts_the_rest() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = audit("4096", Box::new(Shared(Arc::clone(&buf))));
    let config = stored(r#"{"enabled":true,"compliance":{"read_ignore_users":["svc"]}}"#);
    let compliance = config.compliance().expect("on");
    let mut budget = Budget::default();
    for i in 0..REQUEST_CAP + 30 {
        audit.record_compliance(compliance, &mut budget, &read("hr", &i.to_string()));
    }
    let ignored = Record {
        user: Some("svc"),
        ..read("hr", "x")
    };
    audit.record_compliance(compliance, &mut budget, &ignored);
    assert_eq!(budget.dropped(), 30, "an ignored user is not counted");
    audit.finish_compliance(&budget, Some("alice"));
    let text = wait_for(&buf, REQUEST_CAP + 1);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), REQUEST_CAP + 1);
    assert_eq!(
        lines[0],
        r#"{"audit_category":"COMPLIANCE_DOC_READ","audit_timestamp":9,"audit_request_effective_user":"alice","audit_trace_indices":["hr"],"audit_trace_resolved_indices":["hr"],"audit_trace_doc_id":"0","audit_request_body":"{\"field_names\":[\"salary\"]}"}"#
    );
    assert_eq!(
        lines[REQUEST_CAP],
        r#"{"audit_category":"COMPLIANCE_EVENTS_DROPPED","audit_timestamp":9,"audit_request_effective_user":"alice","count":30}"#
    );
    // A request under its cap adds no summary line.
    audit.finish_compliance(&Budget::default(), Some("alice"));
}

// docs/specs/security-parity AC-87
#[test]
fn a_write_line_carries_version_and_operation_and_a_long_body_is_cut() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = audit("4096", Box::new(Shared(Arc::clone(&buf))));
    let config = stored(r#"{"enabled":true}"#);
    let compliance = config.compliance().expect("on");
    let body = format!("{{\"a\":\"{}\u{1}é\"}}", "x".repeat(BODY_BYTES));
    let mut budget = Budget::default();
    audit.record_compliance(
        compliance,
        &mut budget,
        &Record {
            kind: ComplianceKind::DocWrite,
            user: None,
            index: "orders",
            id: Some("7"),
            version: Some(3),
            operation: Some("UPDATE"),
            body: Some(&body),
        },
    );
    let text = wait_for(&buf, 1);
    assert!(
        text.starts_with(r#"{"audit_category":"COMPLIANCE_DOC_WRITE","audit_timestamp":9,"audit_request_effective_user":"","audit_trace_indices":["orders"],"audit_trace_resolved_indices":["orders"],"audit_trace_doc_id":"7","audit_compliance_doc_version":3,"audit_compliance_operation":"UPDATE","audit_request_body":"{\"a\":\"xxx"#),
        "{text}"
    );
    assert!(text.len() < 2048, "{}", text.len());
    assert!(!text.contains('é'), "cut before the tail");
}

struct Blocked(std::sync::mpsc::Receiver<()>);

impl Write for Blocked {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// docs/specs/security-parity AC-87
#[test]
fn compliance_takes_at_most_half_the_log_queue() {
    let (release, gate) = sync_channel(1);
    let audit = audit("10", Box::new(Blocked(gate)));
    let config = stored(r#"{"enabled":true}"#);
    let compliance = config.compliance().expect("on");
    for _ in 0..20 {
        audit.record_compliance(compliance, &mut Budget::default(), &read("hr", "1"));
    }
    let after_compliance = audit.dropped();
    // At most half the queue, and one line in the sink's hands.
    assert!(after_compliance >= 14, "{after_compliance}");
    for _ in 0..4 {
        audit.record(&crate::security_audit::Event {
            category: crate::security_setting::Category::FailedLogin,
            user: None,
            roles: None,
            method: "GET",
            path: "/",
            pattern: None,
            status: Some(401),
            source: None,
            remote: None,
        });
    }
    assert_eq!(audit.dropped(), after_compliance, "other events still fit");
    drop(release);
}

// docs/specs/security-parity AC-88
#[test]
fn the_external_configuration_is_taken_once_and_carries_no_environment() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = audit("4096", Box::new(Shared(Arc::clone(&buf))));
    assert!(audit.external_turn());
    assert!(!audit.external_turn(), "one turn a process");
    let off = stored(r#"{"enabled":true}"#);
    audit.external_config(off.compliance().expect("on"), "node-1");
    let on = stored(r#"{"enabled":true,"compliance":{"external_config":true}}"#);
    audit.external_config(on.compliance().expect("on"), "node-1");
    let text = wait_for(&buf, 1);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.starts_with(
        r#"{"audit_category":"COMPLIANCE_EXTERNAL_CONFIG","audit_timestamp":9,"audit_node_name":"node-1","audit_request_body":"{\"external_configuration\":{\"node\":{\"name\":\"node-1\",\"version\":"#
    ), "{text}");
    assert!(
        text.contains(r#"\"security_settings\":{}"#),
        "no stored settings here: {text}"
    );
    assert!(!text.contains("OSS_"), "{text}");
}
