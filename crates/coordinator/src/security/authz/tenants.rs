//! What tenants a set of roles may use, and whether each is writable.

use std::collections::BTreeMap;

use oss_doc::mapping::json::Json;

use super::{Authz, action_matches, strings};

/// An action a read grant holds.
const READ: &str = "kibana:saved_objects/_/read";
/// An action a write grant holds.
const WRITE: &str = "kibana:saved_objects/_/write";

/// A permission on tenants: the patterns it covers and the actions it grants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TenantPermission {
    /// Tenant name patterns (`*` and `?`).
    pub patterns: Vec<String>,
    /// Action names, wildcard patterns or action group names.
    pub actions: Vec<String>,
}

/// The tenant permissions a role document holds.
pub(super) fn permissions(doc: &Json) -> Vec<TenantPermission> {
    match doc.get("tenant_permissions") {
        Some(Json::Arr(items)) => items
            .iter()
            .map(|p| TenantPermission {
                patterns: strings(p, "tenant_patterns"),
                actions: strings(p, "allowed_actions"),
            })
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            .collect(),
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        _ => Vec::new(),
    }
}

impl Authz {
    /// Of `candidates` (tenant names), the ones any of `roles` grants through
    /// a matching pattern, each with whether a grant writes: a tenant two
    /// roles grant is writable when either does.
    pub fn tenants_granted<'r>(
        &self,
        roles: impl Into<super::Held<'r>>,
        candidates: &[&str],
    ) -> BTreeMap<String, bool> {
        let roles = roles.into();
        // ALLOC: one request's tenant set, at most the stored tenants.
        let mut out: BTreeMap<String, bool> = BTreeMap::new();
        for permission in roles.iter(self).flat_map(|r| r.tenants.iter()) {
            let write = self.grants(&permission.actions, WRITE);
            if !write && !self.grants(&permission.actions, READ) {
                continue;
            }
            for name in candidates {
                if permission.patterns.iter().any(|p| action_matches(p, name)) {
                    // ALLOC: one request's tenant set, at most the stored tenants.
                    let held = out.entry((*name).to_owned()).or_insert(false);
                    *held = *held || write;
                }
            }
        }
        out
    }
}
