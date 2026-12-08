//! Document reads on record: one `COMPLIANCE_DOC_READ` per returned document
//! of a watched index whose returned source holds a watched field, raised by
//! a tap on the response body the handler writes (before `filter_path`), so
//! every read route is seen through one seam
//! ([ADR 0193](../../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).

pub mod fields;
pub mod scan;

use std::sync::Arc;

use oss_coordinator::security::{ComplianceKind, Config};
use oss_rest::{BodyTap, Method, Request};

use super::Audit;
use super::compliance::{Budget, Record};
use scan::{Fields, Scanner, Watch};

/// Path segments of the routes whose answers are writes, never reads: their
/// bodies are not scanned, so a write is not also recorded as a read.
const WRITE_SEGMENTS: [&str; 3] = ["_bulk", "_update", "_create"];

/// Whether `req` is a document write, whose answer is not a read.
#[must_use]
pub fn is_write(req: &Request<'_>) -> bool {
    let path = req.raw_path().split('?').next().unwrap_or_default();
    let mut segments = path.split('/');
    let writes_doc = matches!(req.method(), Method::Put | Method::Post | Method::Delete);
    segments.any(|s| WRITE_SEGMENTS.contains(&s) || (writes_doc && s == "_doc"))
}

/// The tap for `req` when compliance records this user's reads; `None`
/// costs the request nothing more.
#[must_use]
pub fn tap_for(audit: &Arc<Audit>, req: &Request<'_>) -> Option<Box<dyn BodyTap>> {
    if is_write(req) {
        return None;
    }
    let config = audit.compliance()?;
    let compliance = config.audit()?.compliance()?;
    if !compliance.raises(ComplianceKind::DocRead, req.principal()) {
        return None;
    }
    Some(Box::new(ReadTap {
        scanner: Scanner::new(),
        recorder: Recorder {
            audit: Arc::clone(audit),
            config,
            // ALLOC: the user's name, once a request whose reads are recorded.
            user: req.principal().map(str::to_owned),
            budget: Budget::default(),
            // ALLOC: one event body, reused for every document of the request.
            body: String::with_capacity(256),
        },
    }))
}

/// Records the documents one response returns.
struct ReadTap {
    scanner: Scanner,
    recorder: Recorder,
}

struct Recorder {
    audit: Arc<Audit>,
    config: Arc<Config>,
    user: Option<String>,
    budget: Budget,
    body: String,
}

impl Watch for Recorder {
    fn reads(&self, index: &str) -> bool {
        self.config
            .audit()
            .and_then(|a| a.compliance())
            .is_some_and(|c| c.watches_reads(index))
    }

    fn field(&self, index: &str, path: &str) -> bool {
        self.config
            .audit()
            .and_then(|a| a.compliance())
            .is_some_and(|c| c.watches_field(index, path))
    }

    fn values(&self) -> bool {
        !self.budget.full()
            && self
                .config
                .audit()
                .and_then(|a| a.compliance())
                .is_some_and(|c| !c.read_metadata_only())
    }

    fn doc(&mut self, index: &str, id: Option<&str>, fields: &Fields) {
        let Some(compliance) = self.config.audit().and_then(|a| a.compliance()) else {
            return;
        };
        // Past the cap the event is only counted, so nothing is formatted.
        let body = if self.budget.full() {
            None
        } else {
            fields.render(!compliance.read_metadata_only(), &mut self.body);
            Some(self.body.as_str())
        };
        self.audit.record_compliance(
            compliance,
            &mut self.budget,
            &Record {
                kind: ComplianceKind::DocRead,
                user: self.user.as_deref(),
                index,
                id,
                version: None,
                operation: None,
                body,
            },
        );
    }
}

impl BodyTap for ReadTap {
    fn feed(&mut self, data: &[u8]) {
        self.scanner.feed(data, &mut self.recorder);
    }
}

impl Drop for ReadTap {
    fn drop(&mut self) {
        let r = &self.recorder;
        r.audit.finish_compliance(&r.budget, r.user.as_deref());
    }
}
