//! Compliance read and write history on a booted node
//! (docs/specs/security-parity/SPEC.md, slices 17b and 17c).

use super::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use std::io::BufRead;

const ADMIN: &str = "admin:Adm1n!Password";
const API: &str = "/_plugins/_security/api";

fn boot(dir: &TempDir) -> (Node, std::path::PathBuf) {
    let root = dir.path().display().to_string();
    let log = dir.path().join("audit.log");
    let file = log.display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_SECURITY_AUDIT_FILE" => Some(file.clone()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    (node, log)
}

fn send(n: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    let r = support::request_as(
        n.addr(),
        method,
        target,
        body.map(str::as_bytes),
        Some(ADMIN),
    );
    (r.status, r.text())
}

fn writes(log: &std::path::Path, want: usize) -> Vec<String> {
    events(log, "COMPLIANCE_DOC_WRITE", want)
}

fn events(log: &std::path::Path, category: &str, want: usize) -> Vec<String> {
    let tag = format!(r#""audit_category":"{category}""#);
    let until = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(5))
        .unwrap();
    loop {
        let got: Vec<String> = std::fs::File::open(log)
            .map(|f| {
                std::io::BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .filter(|l| l.contains(&tag))
                    .collect()
            })
            .unwrap_or_default();
        if got.len() >= want || std::time::Instant::now() > until {
            return got;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

// docs/specs/security-parity AC-89
#[test]
fn committed_writes_to_a_watched_index_are_on_record() {
    let dir = TempDir::new("boot-compliance-writes");
    let (n, log) = boot(&dir);
    for index in ["orders", "other"] {
        let made = send(&n, "PUT", &format!("/{index}"), None);
        assert_eq!(made.0, 200, "{made:?}");
    }
    // Nothing is recorded before compliance names the index.
    assert_eq!(
        send(&n, "PUT", "/orders/_doc/0", Some(r#"{"total":1}"#)).0,
        201
    );
    let on = send(
        &n,
        "PUT",
        &format!("{API}/audit/config"),
        Some(
            r#"{"enabled":true,"compliance":{"write_watched_indices":["orders"],"write_metadata_only":false}}"#,
        ),
    );
    assert_eq!(on.0, 200, "{on:?}");
    assert_eq!(
        send(&n, "PUT", "/orders/_doc/1", Some(r#"{"total":12}"#)).0,
        201
    );
    let bulk = "{\"index\":{\"_index\":\"orders\",\"_id\":\"2\"}}\n{\"total\":3}\n{\"index\":{\"_index\":\"other\",\"_id\":\"9\"}}\n{\"total\":4}\n";
    let b = support::request_as(
        n.addr(),
        "POST",
        "/_bulk",
        Some(bulk.as_bytes()),
        Some(ADMIN),
    );
    assert_eq!(b.status, 200, "{}", b.text());
    let up = send(
        &n,
        "POST",
        "/orders/_update/1",
        Some(r#"{"doc":{"paid":true}}"#),
    );
    assert_eq!(up.0, 200, "{up:?}");
    assert_eq!(send(&n, "DELETE", "/orders/_doc/1", None).0, 200);
    let got = writes(&log, 4);
    assert_eq!(got.len(), 4, "{got:#?}");
    assert!(
        got[0].contains(r#""audit_trace_doc_id":"1","audit_compliance_doc_version":1,"audit_compliance_operation":"CREATE""#)
            && got[0].contains(r#""audit_request_body":"{\"total\":12}""#)
            && got[0].contains(r#""audit_request_effective_user":"admin""#),
        "{}",
        got[0]
    );
    assert!(
        got[1].contains(r#""audit_trace_doc_id":"2""#) && !got[1].contains("audit_request_body"),
        "a bulk item carries its metadata: {}",
        got[1]
    );
    assert!(
        got[2].contains(r#""audit_compliance_operation":"UPDATE""#)
            && got[2].contains(r#"\"paid\":true"#)
            && got[2].contains(r#"\"total\":12"#),
        "an update carries the merged document: {}",
        got[2]
    );
    assert!(
        got[3].contains(r#""audit_compliance_operation":"DELETE""#),
        "{}",
        got[3]
    );
    assert!(got.iter().all(|l| !l.contains("\"other\"")), "{got:#?}");
}

// docs/specs/security-parity AC-90
#[test]
fn documents_returned_from_a_watched_index_are_on_record() {
    let dir = TempDir::new("boot-compliance-reads");
    let (n, log) = boot(&dir);
    for index in ["orders", "other"] {
        assert_eq!(send(&n, "PUT", &format!("/{index}"), None).0, 200);
        let doc = send(
            &n,
            "PUT",
            &format!("/{index}/_doc/1?refresh=true"),
            Some(r#"{"card":"4111","total":5}"#),
        );
        assert_eq!(doc.0, 201, "{doc:?}");
    }
    let on = send(
        &n,
        "PUT",
        &format!("{API}/audit/config"),
        Some(
            r#"{"enabled":true,"compliance":{"read_metadata_only":false,"read_watched_fields":{"orders":["card"]}}}"#,
        ),
    );
    assert_eq!(on.0, 200, "{on:?}");
    // A write's answer is not a read.
    assert_eq!(
        send(
            &n,
            "PUT",
            "/orders/_doc/2?refresh=true",
            Some(r#"{"total":1}"#)
        )
        .0,
        201
    );
    let got = send(&n, "GET", "/orders/_doc/1", None);
    assert_eq!(got.0, 200, "{got:?}");
    let hidden = send(
        &n,
        "POST",
        "/orders,other/_search?filter_path=hits.total",
        Some(r#"{"query":{"match_all":{}}}"#),
    );
    assert_eq!(hidden.0, 200, "{hidden:?}");
    assert!(!hidden.1.contains("4111"), "{hidden:?}");
    let mget = send(
        &n,
        "POST",
        "/_mget",
        Some(r#"{"docs":[{"_index":"other","_id":"1"},{"_index":"orders","_id":"2"}]}"#),
    );
    assert_eq!(mget.0, 200, "{mget:?}");
    let reads = events(&log, "COMPLIANCE_DOC_READ", 2);
    assert_eq!(
        reads.len(),
        2,
        "GET and the filtered search, nothing else: {reads:#?}"
    );
    for line in &reads {
        assert!(
            line.contains(r#""audit_trace_indices":["orders"]"#)
                && line.contains(r#""audit_trace_doc_id":"1""#)
                && line.contains(r#""audit_request_effective_user":"admin""#)
                && line.contains(r#""audit_request_body":"{\"card\":\"4111\"}""#),
            "{line}"
        );
    }
    assert!(events(&log, "COMPLIANCE_DOC_WRITE", 0).is_empty());
}
