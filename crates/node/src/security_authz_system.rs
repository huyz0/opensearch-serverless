//! System indices: the indices a caller that is not `all_access` may not
//! name, whatever its grants, as stock's `system_indices` list does
//! ([ADR 0150](../../../docs/adr/0150-authorization-by-resolved-names-and-per-item-checks.md)).
//! The names are checked as written; a pattern request is refused or served
//! by the route as it is without this, and an alias onto one is not followed.

use oss_coordinator::security::{Config, Who};
use oss_coordinator::system_indices::SystemIndices;

/// The indices of the stock plugins that hold their configuration, history
/// and models. An operator's `OSS_SYSTEM_INDEX_PATTERNS` adds to them.
const STOCK: &str = ".opendistro_security,.opendistro-alerting-config,.opendistro-alerting-alert*,\
.opendistro-alerting-finding*,.opendistro-ism-config,.opendistro-ism-managed-index-history*,\
.plugins-ml-*,.opensearch-sap-*";

/// The names a caller that is not `all_access` may not read or write.
#[derive(Debug, Clone)]
pub struct SystemGuard {
    stock: SystemIndices,
    configured: SystemIndices,
}

impl SystemGuard {
    /// The stock plugins' system indices and the operator's `configured` list.
    #[must_use]
    pub fn new(configured: &str) -> Self {
        Self {
            stock: SystemIndices::parse(STOCK),
            configured: SystemIndices::parse(configured),
        }
    }

    /// Whether `names` hold a system index that `user` may not name.
    #[must_use]
    pub fn refuses(&self, config: &Config, user: Who<'_>, names: &[&str]) -> bool {
        names
            .iter()
            .any(|n| self.stock.contains(n) || self.configured.contains(n))
            && !config.all_access(user)
    }
}

impl Default for SystemGuard {
    fn default() -> Self {
        Self::new("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_and_configured_names_are_system_indices() {
        let guard = SystemGuard::new(".mine*");
        assert!(guard.stock.contains(".opendistro-alerting-config"));
        assert!(guard.stock.contains(".plugins-ml-model"));
        assert!(guard.configured.contains(".mine-1"));
        assert!(!guard.stock.contains("logs"));
        assert!(!guard.configured.contains(".kibana_1"));
    }
}
