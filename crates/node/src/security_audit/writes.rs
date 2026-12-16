//! Document writes on record: one `COMPLIANCE_DOC_WRITE` per committed item
//! in a watched index, raised on the node that answers the REST request,
//! after the write is committed
//! ([ADR 0193](../../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).

use std::sync::{Arc, OnceLock};

use oss_coordinator::security::{Compliance, ComplianceKind, Config};
use oss_writer::bulk::{Item, ItemResult};
use oss_writer::index::Outcome;

use super::Audit;
use super::compliance::{BODY_BYTES, Budget, Record};

/// Where the write routes find the node's audit log once security is
/// assembled; empty on a node without security, and the routes record nothing.
pub type Slot = Arc<OnceLock<Arc<Audit>>>;

/// What one request's writes are recorded against, decided once a request.
pub struct Plan {
    audit: Arc<Audit>,
    config: Arc<Config>,
    user: Option<String>,
}

impl Plan {
    /// The plan for a request by `user`, when compliance is on and records
    /// this user's writes; `None` costs the request nothing more.
    #[must_use]
    pub fn of(slot: &Slot, user: Option<&str>) -> Option<Self> {
        let audit = slot.get()?;
        let config = audit.compliance()?;
        let compliance = config.audit()?.compliance()?;
        compliance
            .raises(ComplianceKind::DocWrite, user)
            .then(|| Self {
                audit: Arc::clone(audit),
                config: Arc::clone(&config),
                // ALLOC: the user's name, once a request whose writes are recorded.
                user: user.map(str::to_owned),
            })
    }

    /// Whether a write carries its document (`write_metadata_only` is off).
    /// The index is checked when the item is recorded: a request may name an
    /// alias, and the item names the index written.
    #[must_use]
    pub fn wants_body(&self) -> bool {
        self.config
            .audit()
            .and_then(|a| a.compliance())
            .is_some_and(|c| !c.write_metadata_only())
    }

    /// Records each committed item of `items` in a watched index, within the
    /// request's cap. `body` is the document of a single-item write, when the
    /// route kept one (at most [`BODY_BYTES`]); deletes carry none.
    pub fn record(&self, items: &[Item], body: Option<&[u8]>) {
        if let Some(compliance) = self.config.audit().and_then(|a| a.compliance()) {
            record_items(&self.audit, compliance, self.user.as_deref(), items, body);
        }
    }
}

/// [`Plan::record`] against `compliance`.
pub fn record_items(
    audit: &Audit,
    compliance: &Compliance,
    user: Option<&str>,
    items: &[Item],
    body: Option<&[u8]>,
) {
    let mut budget = Budget::default();
    for item in items {
        let ItemResult::Written { written, .. } = &item.result else {
            continue;
        };
        let operation = match written.outcome {
            Outcome::Created => "CREATE",
            Outcome::Updated => "UPDATE",
            Outcome::Deleted => "DELETE",
            // A delete of an id with no document wrote nothing anyone could read.
            Outcome::NotFound => continue,
        };
        if !compliance.watches_writes(&item.index) {
            continue;
        }
        let text = body
            .filter(|_| operation != "DELETE" && !compliance.write_metadata_only())
            .map(|b| &b[..b.len().min(BODY_BYTES)])
            .map(String::from_utf8_lossy);
        audit.record_compliance(
            compliance,
            &mut budget,
            &Record {
                kind: ComplianceKind::DocWrite,
                user,
                index: &item.index,
                id: Some(&item.id),
                version: u64::try_from(written.version).ok(),
                operation: Some(operation),
                body: text.as_deref(),
            },
        );
    }
    audit.finish_compliance(&budget, user);
}

/// The first [`BODY_BYTES`] of `source`, kept for the event when `plan`
/// wants writes to carry their document.
#[must_use]
pub fn kept(plan: Option<&Plan>, source: &[u8]) -> Option<Vec<u8>> {
    plan.filter(|p| p.wants_body())
        // ALLOC: at most BODY_BYTES, once a single-document write that is recorded with its document.
        .map(|_| source[..source.len().min(BODY_BYTES)].to_vec())
}

#[cfg(test)]
mod tests;
