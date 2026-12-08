//! A certificate reload on the audit log
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)): who asked,
//! the node, the serial and end of validity before and after, and the outcome. Stock has no
//! category for it; every attempt is written, whatever the categories say, as a configuration
//! change is.

use std::sync::atomic::Ordering;

use super::{Audit, quoted};

/// One reload attempt.
pub struct Reload<'a> {
    /// Who asked.
    pub user: &'a str,
    /// The node that reloaded.
    pub node: &'a str,
    /// The leaf's serial and `not_after` before.
    pub old: Option<(&'a str, &'a str)>,
    /// The leaf's serial and `not_after` after, when it changed.
    pub new: Option<(&'a str, &'a str)>,
    /// `updated`, `unchanged`, or why it was refused.
    pub outcome: &'a str,
}

impl Audit {
    /// Records a certificate reload attempt.
    pub fn record_cert_reload(&self, r: &Reload<'_>) {
        let Some(queue) = &self.queue else {
            return;
        };
        // ALLOC: one line, once a reload; each field is cut to FIELD_BYTES.
        let mut line =
            String::from("{\"audit_category\":\"SSL_CERTS_RELOAD\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_request_effective_user\":");
        quoted(&mut line, r.user);
        line.push_str(",\"audit_node_id\":");
        quoted(&mut line, r.node);
        for (key, cert) in [("old", r.old), ("new", r.new)] {
            if let Some((serial, not_after)) = cert {
                line.push_str(",\"");
                line.push_str(key);
                line.push_str("_serial_number\":");
                quoted(&mut line, serial);
                line.push_str(",\"");
                line.push_str(key);
                line.push_str("_not_after\":");
                quoted(&mut line, not_after);
            }
        }
        line.push_str(",\"outcome\":");
        quoted(&mut line, r.outcome);
        line.push_str("}\n");
        if queue.try_send((false, line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Shared, tests::wait_for};
    use super::*;
    use crate::security_setting::read_audit;
    use std::sync::{Arc, Mutex};

    fn audit(buf: &Arc<Mutex<Vec<u8>>>) -> Arc<Audit> {
        let settings = read_audit(&|_: &str| None).expect("defaults");
        Audit::start(
            settings,
            Some(Box::new(Shared(Arc::clone(buf)))),
            Box::new(|| 9),
        )
        .expect("audit")
    }

    // docs/specs/security-parity AC-66
    #[test]
    fn a_reload_is_written_with_both_certificates_and_the_outcome() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let a = audit(&buf);
        a.record_cert_reload(&Reload {
            user: "ad\"min",
            node: "n1",
            old: Some(("01", "2027-01-01T00:00:00Z")),
            new: Some(("02", "2028-01-01T00:00:00Z")),
            outcome: "updated",
        });
        assert_eq!(
            wait_for(&buf, 1),
            "{\"audit_category\":\"SSL_CERTS_RELOAD\",\"audit_timestamp\":9,\"audit_request_effective_user\":\"ad\\\"min\",\"audit_node_id\":\"n1\",\"old_serial_number\":\"01\",\"old_not_after\":\"2027-01-01T00:00:00Z\",\"new_serial_number\":\"02\",\"new_not_after\":\"2028-01-01T00:00:00Z\",\"outcome\":\"updated\"}\n"
        );
    }

    // docs/specs/security-parity AC-66
    #[test]
    fn a_refusal_keeps_only_what_is_known_and_a_long_reason_is_cut() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let a = audit(&buf);
        let reason = format!("x{}", "é".repeat(400));
        a.record_cert_reload(&Reload {
            user: "admin",
            node: "n1",
            old: None,
            new: None,
            outcome: &reason,
        });
        let text = wait_for(&buf, 1);
        assert!(!text.contains("serial"), "{text}");
        let line: serde_json::Value = serde_json::from_str(&text).expect("json");
        let outcome = line["outcome"].as_str().expect("outcome");
        assert_eq!(
            outcome.len(),
            255,
            "cut to FIELD_BYTES on a character boundary"
        );
        assert!(reason.starts_with(outcome));
    }
}
