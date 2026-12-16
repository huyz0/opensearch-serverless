//! Committed writes on record (docs/specs/security-parity/SPEC.md, slice 17b).

use std::sync::{Arc, Mutex};

use oss_coordinator::security::StoredAudit;
use oss_rest::Exception;
use oss_writer::bulk::{Item, ItemResult};
use oss_writer::index::{Outcome, Written};

use super::*;
use crate::security_audit::Shared;
use crate::security_audit::compliance::REQUEST_CAP;
use crate::security_audit::tests::wait_for;
use crate::security_setting::read_audit;

fn audit(buf: &Arc<Mutex<Vec<u8>>>) -> Arc<Audit> {
    let settings = read_audit(&|_: &str| None).expect("valid");
    Audit::start(
        settings,
        Some(Box::new(Shared(Arc::clone(buf)))),
        Box::new(|| 5),
    )
    .expect("start")
}

fn written(index: &str, id: &str, outcome: Outcome, version: i64) -> Item {
    Item {
        action: "index",
        index: index.to_owned(),
        id: id.to_owned(),
        result: ItemResult::Written {
            written: Written {
                outcome,
                version,
                seq_no: 0,
                primary_term: 1,
            },
            forced_refresh: false,
        },
    }
}

fn stored(body: &str) -> StoredAudit {
    StoredAudit::from_body(body.as_bytes()).expect("valid")
}

// docs/specs/security-parity AC-89
#[test]
fn each_committed_item_in_a_watched_index_is_on_record() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = audit(&buf);
    let config = stored(r#"{"enabled":true,"compliance":{"write_watched_indices":["orders*"]}}"#);
    let compliance = config.compliance().expect("on");
    let failed = Item {
        action: "index",
        index: "orders".to_owned(),
        id: "f".to_owned(),
        result: ItemResult::Failed {
            status: 409,
            error: Exception::new("version_conflict_engine_exception", "x"),
        },
    };
    let noop = Item {
        result: ItemResult::Noop {
            version: 2,
            seq_no: 1,
            primary_term: 1,
        },
        ..written("orders", "n", Outcome::Updated, 2)
    };
    let items = [
        written("orders", "1", Outcome::Created, 1),
        written("orders-eu", "2", Outcome::Updated, 4),
        written("orders", "3", Outcome::Deleted, 2),
        written("orders", "4", Outcome::NotFound, 1),
        written("other", "5", Outcome::Created, 1),
        written("security-auditlog-2026.12.08", "6", Outcome::Created, 1),
        failed,
        noop,
    ];
    record_items(&audit, compliance, Some("bob"), &items, Some(b"{\"a\":1}"));
    let text = wait_for(&buf, 3);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(
        lines[0],
        r#"{"audit_category":"COMPLIANCE_DOC_WRITE","audit_timestamp":5,"audit_request_effective_user":"bob","audit_trace_indices":["orders"],"audit_trace_resolved_indices":["orders"],"audit_trace_doc_id":"1","audit_compliance_doc_version":1,"audit_compliance_operation":"CREATE"}"#,
        "metadata only by default"
    );
    assert!(lines[1].contains(r#""audit_trace_doc_id":"2","audit_compliance_doc_version":4,"audit_compliance_operation":"UPDATE""#), "{}", lines[1]);
    assert!(
        lines[2].contains(r#""audit_compliance_operation":"DELETE""#),
        "{}",
        lines[2]
    );
}

// docs/specs/security-parity AC-89
#[test]
fn the_document_is_carried_when_metadata_only_is_off_and_a_bulk_is_capped() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = audit(&buf);
    let config = stored(
        r#"{"enabled":true,"compliance":{"write_watched_indices":["*"],"write_metadata_only":false,"write_ignore_users":["loader"]}}"#,
    );
    let compliance = config.compliance().expect("on");
    record_items(
        &audit,
        compliance,
        Some("bob"),
        &[written("orders", "1", Outcome::Created, 1)],
        Some(br#"{"total":12}"#),
    );
    record_items(
        &audit,
        compliance,
        Some("bob"),
        &[written("orders", "1", Outcome::Deleted, 2)],
        Some(br#"{"total":12}"#),
    );
    let text = wait_for(&buf, 2);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].ends_with(r#""audit_request_body":"{\"total\":12}"}"#),
        "{}",
        lines[0]
    );
    assert!(
        !lines[1].contains("audit_request_body"),
        "a delete carries none: {}",
        lines[1]
    );

    let many: Vec<Item> = (0..REQUEST_CAP + 5)
        .map(|i| written("orders", &i.to_string(), Outcome::Created, 1))
        .collect();
    record_items(&audit, compliance, Some("bob"), &many, None);
    let text = wait_for(&buf, 2 + REQUEST_CAP + 1);
    assert_eq!(
        text.lines().count(),
        2 + REQUEST_CAP + 1,
        "the cap and one summary"
    );
    assert!(text.lines().last().unwrap_or("").contains(r#""count":5"#));

    let before = text.lines().count();
    record_items(&audit, compliance, Some("loader"), &many, None);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        wait_for(&buf, before).lines().count(),
        before,
        "an ignored user"
    );
}
