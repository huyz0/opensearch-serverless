//! Whether a caller holds one named tenant, without listing the tenants
//! ([ADR 0190](../../../../docs/adr/0190-sharded-security-directory-sets.md)).

use super::config::{Config, Who};
use super::source::{Lookup, LookupError, Source};

impl Config {
    /// Reads tenants the snapshot does not hold from `source`.
    #[must_use]
    pub fn with_tenant_source(mut self, source: Source) -> Self {
        self.tenant_source = source;
        self
    }

    fn tenant_exists(&self, name: &str) -> Result<bool, LookupError> {
        if matches!(name, "global_tenant" | "admin_tenant")
            || self.tenants.iter().any(|t| t == name)
        {
            return Ok(true);
        }
        match self.tenant_source.lookup(name) {
            Lookup::Found(_) => Ok(true),
            Lookup::Absent => Ok(false),
            Lookup::Failed(e) => Err(e),
        }
    }

    /// Whether `who` holds the tenant `name`, and whether it is writable:
    /// their own private one; for the administrator any that exists; for
    /// anyone else one a role's tenant patterns grant and that exists. Only
    /// a granted name is looked up, so a request costs at most one lookup.
    ///
    /// # Errors
    ///
    /// [`LookupError`] when a stored name could not be looked up: not an
    /// answer either way.
    pub fn tenant_held<'a>(
        &self,
        who: impl Into<Who<'a>>,
        name: &str,
    ) -> Result<Option<bool>, LookupError> {
        let who = who.into();
        if name == who.name {
            return Ok(Some(true));
        }
        if self.is_admin(who) {
            return Ok(self.tenant_exists(name)?.then_some(true));
        }
        let granted = self.authz.tenants_granted(
            super::authz::Held::new(&self.roles_of(who), who.permissions),
            &[name],
        );
        match granted.get(name) {
            None => Ok(None),
            Some(writable) => Ok(self.tenant_exists(name)?.then_some(*writable)),
        }
    }
}
