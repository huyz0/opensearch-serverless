//! Whether one user's own grants cover a role, as stock checks when an API
//! token is created: a token never holds more than its creator.

use super::authz::Role;
use super::config::{Config, Who};

impl Config {
    /// Whether `who` holds every cluster action and every index action of
    /// `role`, on each of its patterns and with no document or field
    /// restriction of its own. A role with tenant permissions is never covered.
    pub fn allows_role<'a>(&self, who: impl Into<Who<'a>>, role: &Role) -> bool {
        let who = who.into();
        if !role.tenants.is_empty() {
            return false;
        }
        let cluster = self.authz.expand(&role.cluster);
        if !cluster
            .iter()
            .all(|action| self.cluster_allows(who, action))
        {
            return false;
        }
        role.indices.iter().all(|permission| {
            let actions = self.authz.expand(&permission.actions);
            permission.patterns.iter().all(|pattern| {
                actions.iter().all(|action| {
                    self.index_scope(who, action, &[pattern.as_str()])
                        .is_some_and(|s| {
                            s.query.is_none() && s.hidden.is_empty() && s.masked.is_empty()
                        })
                })
            })
        })
    }
}
