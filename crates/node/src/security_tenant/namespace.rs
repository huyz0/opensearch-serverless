//! The index a Dashboards tenant's saved objects live in
//! ([ADR 0180](../../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).

use std::borrow::Cow;

/// The Dashboards index every tenant namespace is derived from.
pub const DASHBOARDS_INDEX: &str = ".kibana";

/// Java's `String.hashCode`: over UTF-16 code units, wrapping, signed.
#[must_use]
pub fn java_hash(text: &str) -> i32 {
    text.encode_utf16()
        .fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(i32::from(u)))
}

/// `tenant` lowercased with everything outside `[a-z0-9]` removed.
fn sanitized(tenant: &str) -> String {
    // ALLOC: one tenant index name, shorter than the 256-byte tenant header.
    tenant
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// The version a Dashboards name carries: `Some(None)` for `.kibana`,
/// `Some(Some(n))` for `.kibana_<digits>`, `None` for any other name.
fn version(name: &str) -> Option<Option<&str>> {
    if name == DASHBOARDS_INDEX {
        return Some(None);
    }
    let digits = name.strip_prefix(".kibana_")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(Some(digits))
}

/// What a tenant's requests read Dashboards names as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantMap {
    infix: String,
}

impl TenantMap {
    /// The map for the resolved (not global) tenant `tenant`.
    #[must_use]
    pub fn new(tenant: &str) -> Self {
        Self {
            infix: format!("{}_{}", java_hash(tenant), sanitized(tenant)),
        }
    }

    /// The tenant index for the Dashboards name `name`: `Ok(None)` for a name
    /// that is not a Dashboards name, and an error for a `.kibana_` name that
    /// is not one of the two shapes (another tenant's index, or a guess at it).
    ///
    /// # Errors
    ///
    /// The refused name.
    pub fn index(&self, name: &str) -> Result<Option<String>, String> {
        match version(name) {
            Some(None) => Ok(Some(format!("{DASHBOARDS_INDEX}_{}", self.infix))),
            Some(Some(n)) => Ok(Some(format!("{DASHBOARDS_INDEX}_{}_{n}", self.infix))),
            None if name.starts_with(".kibana") => Err(name.to_owned()),
            None => Ok(None),
        }
    }

    /// As [`TenantMap::index`], borrowing a name that is not a Dashboards name.
    ///
    /// # Errors
    ///
    /// The refused name.
    pub fn map<'n>(&self, name: &'n str) -> Result<Cow<'n, str>, String> {
        Ok(match self.index(name)? {
            Some(mapped) => Cow::Owned(mapped),
            None => Cow::Borrowed(name),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_javas() {
        assert_eq!(java_hash(""), 0);
        assert_eq!(java_hash("admin"), 92_668_751);
        assert_eq!(java_hash("Aa"), java_hash("BB"));
        assert_eq!(java_hash("tenant-a-long-name-here"), -458_024_560);
    }

    #[test]
    fn a_name_maps_to_the_tenants_index_and_versions_keep_their_number() {
        let map = TenantMap::new("admin");
        assert_eq!(map.map(".kibana").unwrap(), ".kibana_92668751_admin");
        assert_eq!(map.map(".kibana_7").unwrap(), ".kibana_92668751_admin_7");
        assert_eq!(map.map("orders").unwrap(), "orders");
        let negative = TenantMap::new("tenant-a-long-name-here");
        assert!(negative.map(".kibana").unwrap().starts_with(".kibana_-"));
    }

    #[test]
    fn another_kibana_name_is_refused_so_no_tenant_can_name_anothers_index() {
        let map = TenantMap::new("admin");
        for bad in [
            ".kibana_92668751_admin",
            ".kibana_",
            ".kibana_x",
            ".kibana_1_2",
            ".kibana-old",
            ".kibana_task_manager",
        ] {
            assert!(map.map(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn colliding_tenants_are_told_apart_by_their_exact_name_not_the_index() {
        // Same hash, and same sanitised suffix after lowercasing: the index
        // collides, which the `_meta.tenant` stamp (created with the index)
        // turns into a refusal.
        assert_eq!(
            TenantMap::new("Aa")
                .index(".kibana")
                .unwrap()
                .unwrap()
                .rsplit('_')
                .next(),
            Some("aa")
        );
        assert_ne!(TenantMap::new("a_b"), TenantMap::new("ab"));
    }
}
