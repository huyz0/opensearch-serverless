//! Compliance events: document reads and writes, and reads and writes of the
//! security configuration, recorded per document within a per-request cap
//! ([ADR 0193](../../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_coordinator::security::{Compliance, ComplianceKind, Config};

use super::{Audit, quoted};

/// The most compliance events one request builds; the rest are counted.
pub const REQUEST_CAP: usize = 100;

/// The most bytes of a document or field list an event carries.
pub const BODY_BYTES: usize = 1536;

/// One compliance event, as the hook saw it.
pub struct Record<'a> {
    /// What happened.
    pub kind: ComplianceKind,
    /// The user the request acted as, when known.
    pub user: Option<&'a str>,
    /// The concrete index.
    pub index: &'a str,
    /// The document id, when there is one.
    pub id: Option<&'a str>,
    /// The document's version after a write.
    pub version: Option<u64>,
    /// `CREATE`, `UPDATE` or `DELETE` for a write.
    pub operation: Option<&'a str>,
    /// JSON text: the fields read, or the document written; cut at [`BODY_BYTES`].
    pub body: Option<&'a str>,
}

/// What one request has built against [`REQUEST_CAP`].
#[derive(Debug, Default)]
pub struct Budget {
    built: usize,
    dropped: u64,
}

impl Budget {
    /// Events this request did not build because it reached its cap.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Whether this request has built all the events its cap allows.
    #[must_use]
    pub fn full(&self) -> bool {
        self.built >= REQUEST_CAP
    }
}

/// Appends `text` to `out` as a JSON string, cut at `limit` bytes on a
/// character boundary.
fn escaped(out: &mut String, text: &str, limit: usize) {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    out.push('"');
    for c in text[..end].chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                // At most six bytes, into the line already reserved.
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Audit {
    /// The configuration in force when compliance events are on: the stored
    /// audit document's `enabled` and `compliance.enabled` are both true.
    /// `None` costs the caller nothing more.
    #[must_use]
    pub fn compliance(&self) -> Option<Arc<Config>> {
        self.queue.as_ref()?;
        let (state, _) = self.stored.as_ref()?;
        let config = state.config().ok()?;
        config.audit()?.compliance()?;
        Some(config)
    }

    /// Records `record` when `compliance` raises its kind for its user and the
    /// request is within its cap; past the cap it is only counted in `budget`.
    pub fn record_compliance(
        &self,
        compliance: &Compliance,
        budget: &mut Budget,
        record: &Record<'_>,
    ) {
        let Some(queue) = &self.queue else {
            return;
        };
        if !compliance.raises(record.kind, record.user) {
            return;
        }
        if budget.built >= REQUEST_CAP {
            budget.dropped = budget.dropped.saturating_add(1);
            return;
        }
        budget.built = budget.built.saturating_add(1);
        // ALLOC: one line a recorded event, at most REQUEST_CAP a request, each under 2 KiB.
        let mut line = String::with_capacity(256);
        line.push_str("{\"audit_category\":\"");
        line.push_str(record.kind.name());
        line.push_str("\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_request_effective_user\":");
        quoted(&mut line, record.user.unwrap_or(""));
        line.push_str(",\"audit_trace_indices\":[");
        quoted(&mut line, record.index);
        line.push_str("],\"audit_trace_resolved_indices\":[");
        quoted(&mut line, record.index);
        line.push(']');
        if let Some(id) = record.id {
            line.push_str(",\"audit_trace_doc_id\":");
            quoted(&mut line, id);
        }
        if let Some(version) = record.version {
            line.push_str(",\"audit_compliance_doc_version\":");
            line.push_str(&version.to_string());
        }
        if let Some(operation) = record.operation {
            line.push_str(",\"audit_compliance_operation\":");
            quoted(&mut line, operation);
        }
        if let Some(body) = record.body {
            line.push_str(",\"audit_request_body\":");
            escaped(&mut line, body, BODY_BYTES);
        }
        line.push_str("}\n");
        self.send(queue, record.kind.name(), line, true);
    }

    /// Ends a request's compliance events: when its cap dropped some, one
    /// line saying how many.
    pub fn finish_compliance(&self, budget: &Budget, user: Option<&str>) {
        let Some(queue) = &self.queue else {
            return;
        };
        if budget.dropped == 0 {
            return;
        }
        // ALLOC: one line a request that passed its cap.
        let mut line =
            String::from("{\"audit_category\":\"COMPLIANCE_EVENTS_DROPPED\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_request_effective_user\":");
        quoted(&mut line, user.unwrap_or(""));
        line.push_str(",\"count\":");
        line.push_str(&budget.dropped.to_string());
        line.push_str("}\n");
        self.send(queue, "COMPLIANCE_EVENTS_DROPPED", line, true);
    }

    /// Takes the one turn a process has to raise the external configuration
    /// event: true for the first caller only, as stock logs it once at start.
    #[must_use]
    pub fn external_turn(&self) -> bool {
        !self.external_raised.load(Ordering::Relaxed)
            && !self.external_raised.swap(true, Ordering::Relaxed)
    }

    /// Raises the external configuration event when `compliance` has it on:
    /// the node's name and version and an allowlist of the persisted security
    /// settings it holds, never its environment. Called once a process, by
    /// whoever took [`Audit::external_turn`].
    pub fn external_config(&self, compliance: &Compliance, node: &str) {
        if !compliance.raises(ComplianceKind::External, None) {
            return;
        }
        let Some(queue) = &self.queue else {
            return;
        };
        let held = self.stored.as_ref().map(|(_, rt)| rt.current());
        // ALLOC: one body once a process.
        let mut body = String::from("{\"external_configuration\":{\"node\":{\"name\":");
        quoted(&mut body, node);
        body.push_str(",\"version\":");
        quoted(&mut body, env!("CARGO_PKG_VERSION"));
        body.push_str("},\"security_settings\":{");
        if let Some(held) = held {
            // An allowlist: switches and counts, never an address or a key.
            let _ = std::fmt::Write::write_fmt(
                &mut body,
                format_args!(
                    "\"restapi.admin.enabled\":{},\"unsupported.allow_config_write\":{},\"audit.index\":{},\"audit.config.window_seconds\":{},\"audit.webhook\":{},\"obo.enabled\":{},\"kerberos.acceptor_principals\":{},\"kerberos.clock_skew_seconds\":{},\"saml.settings\":{}",
                    held.admin_api,
                    held.allow_config_write,
                    held.audit_index,
                    held.audit_window_secs,
                    held.audit_webhook.is_some(),
                    held.obo_enabled,
                    held.kerberos_principals.len(),
                    held.kerberos_skew_secs,
                    held.saml.len(),
                ),
            );
        }
        body.push_str("}}}");
        // ALLOC: one line once a process.
        let mut line =
            String::from("{\"audit_category\":\"COMPLIANCE_EXTERNAL_CONFIG\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_node_name\":");
        quoted(&mut line, node);
        line.push_str(",\"audit_request_body\":");
        escaped(&mut line, &body, 4096);
        line.push_str("}\n");
        self.send(queue, ComplianceKind::External.name(), line, true);
    }
}

#[cfg(test)]
mod tests;
