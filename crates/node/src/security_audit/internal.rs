//! Reads and writes of the security configuration on record: one event per
//! answered request to the security REST API, raised by the router's
//! response hook so no management route can be missed; and the external
//! configuration event, raised once a process
//! ([ADR 0193](../../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).

use std::sync::Arc;

use oss_coordinator::security::ComplianceKind;
use oss_rest::{BodyTap, Method, Request, ResponseHook};

use super::Audit;
use super::compliance::{Budget, Record};

/// The index stock keeps its security configuration in, named by the events.
pub const SECURITY_INDEX: &str = ".opendistro_security";

const PREFIXES: [&str; 2] = ["/_plugins/_security/api/", "/_opendistro/_security/api/"];

/// The configuration type a management path names, as stock's document id.
#[must_use]
pub fn config_type(path: &str) -> Option<&str> {
    let rest = PREFIXES.iter().find_map(|p| path.strip_prefix(p))?;
    let first = rest.split(['/', '?']).next().filter(|s| !s.is_empty())?;
    Some(match first {
        "securityconfig" => "config",
        "user" | "internalusers" => "internalusers",
        "actiongroup" | "actiongroups" => "actiongroups",
        other => other,
    })
}

/// The response hook that raises the security configuration events.
pub struct InternalConfig {
    audit: Arc<Audit>,
    node: String,
}

impl InternalConfig {
    /// A hook recording through `audit`, naming node `node` in the external
    /// configuration event.
    #[must_use]
    pub fn new(audit: Arc<Audit>, node: &str) -> Self {
        Self {
            audit,
            node: node.to_owned(),
        }
    }
}

impl ResponseHook for InternalConfig {
    fn tap(&self, req: &Request<'_>) -> Option<Box<dyn BodyTap>> {
        super::reads::tap_for(&self.audit, req)
    }

    fn after(&self, req: &Request<'_>, status: u16) {
        let kind = config_type(req.raw_path());
        // Past the node's first answer, a request off the API costs one atomic load.
        let first = self.audit.external_turn();
        if kind.is_none() && !first {
            return;
        }
        let Some(config) = self.audit.compliance() else {
            return;
        };
        let Some(compliance) = config.audit().and_then(|a| a.compliance()) else {
            return;
        };
        if first {
            self.audit.external_config(compliance, &self.node);
        }
        if !(200..300).contains(&status) {
            return;
        }
        let Some(kind) = kind else {
            return;
        };
        let event = if req.method() == Method::Get || req.method() == Method::Head {
            ComplianceKind::InternalRead
        } else {
            ComplianceKind::InternalWrite
        };
        let mut budget = Budget::default();
        self.audit.record_compliance(
            compliance,
            &mut budget,
            &Record {
                kind: event,
                user: req.principal(),
                index: SECURITY_INDEX,
                id: Some(kind),
                version: None,
                operation: None,
                body: None,
            },
        );
    }
}
