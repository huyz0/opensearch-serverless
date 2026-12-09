//! System indices: the indices a caller that is not `all_access` may not
//! name, whatever its grants, as stock's `system_indices` list does
//! ([ADR 0150](../../../docs/adr/0150-authorization-by-resolved-names-and-per-item-checks.md)).
//! The names are checked as written; a pattern request is refused or served
//! by the route as it is without this, and an alias onto one is not followed.

use oss_coordinator::security::{Config, Who};
use std::sync::Arc;

use oss_coordinator::system_indices::{LiveSystemIndices, SystemIndices};

/// The indices of the stock plugins that hold their configuration, history
/// and models. The operator's `serverless.system_indices.patterns` adds to them.
const STOCK: &str = ".opendistro_security,.opendistro-alerting-config,.opendistro-alerting-alert*,\
.opendistro-alerting-finding*,.opendistro-ism-config,.opendistro-ism-managed-index-history*,\
.plugins-ml-*,.opensearch-sap-*";

/// The names a caller that is not `all_access` may not read or write.
#[derive(Debug, Clone)]
pub struct SystemGuard {
    stock: SystemIndices,
    configured: Arc<LiveSystemIndices>,
}

impl SystemGuard {
    /// The stock plugins' system indices and the operator's `configured` list.
    #[must_use]
    pub fn new(configured: &str) -> Self {
        Self {
            stock: SystemIndices::parse(STOCK),
            configured: Arc::new(LiveSystemIndices::fixed(configured)),
        }
    }

    /// The stock plugins' system indices and the operator's list as it is
    /// while the node runs.
    #[must_use]
    pub fn live(configured: Arc<LiveSystemIndices>) -> Self {
        Self {
            stock: SystemIndices::parse(STOCK),
            configured,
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

impl SystemGuard {
    /// Whether `user` may read `refs` through a filtered route. With
    /// `do_not_fail_on_forbidden` a search over a list needs one readable name:
    /// the handler then keeps only those it may read.
    #[must_use]
    pub fn filtered_allows(
        &self,
        config: &Config,
        user: Who<'_>,
        action: &str,
        refs: &[&str],
        pattern: &str,
    ) -> bool {
        let reads = |names: &[&str]| {
            !self.refuses(config, user, names) && config.index_scope(user, action, names).is_some()
        };
        if refs.len() > 1 && action == "indices:data/read/search" && Self::drops_forbidden(config) {
            return refs.iter().any(|n| reads(&[n]));
        }
        // A plain name with no grant of its own may be an alias onto a granted index: the
        // handler resolves it and checks the members, answering one 403 whatever fails. Only a
        // caller that holds the action somewhere gets that far, so nobody else costs a read.
        let plain = |n: &str| !n.is_empty() && !n.contains(['*', '?', ',']) && n != "_all";
        if matches!(pattern, "/{index}/_search" | "/{index}/_count")
            && refs.len() == 1
            && refs.iter().all(|n| plain(n))
            && !self.refuses(config, user, refs)
        {
            return reads(refs) || config.grants_anywhere(user, action);
        }
        reads(refs)
    }
}

/// Whether the stored `key` of the configuration's `dynamic` object is true.
fn flag(config: &Config, key: &str) -> bool {
    matches!(
        config.stored().dynamic().and_then(|d| d.get(key)),
        Some(oss_doc::mapping::json::Json::Bool(true))
    )
}

impl SystemGuard {
    /// Whether the configuration drops forbidden names from a list instead
    /// of refusing it (`do_not_fail_on_forbidden`).
    #[must_use]
    pub fn drops_forbidden(config: &Config) -> bool {
        flag(config, "do_not_fail_on_forbidden")
    }

    /// Whether a list with nothing left to read answers empty instead of
    /// refusing (`do_not_fail_on_forbidden_empty`).
    #[must_use]
    pub fn empty_when_none_left(config: &Config) -> bool {
        flag(config, "do_not_fail_on_forbidden_empty")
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
