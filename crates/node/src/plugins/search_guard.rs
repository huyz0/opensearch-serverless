//! The check a plugin's search goes through on a node with security on: the
//! caller must be granted every index it names whole, with no document-level
//! query and no hidden field, since the search a plugin runs carries no
//! security view to apply them.

use std::sync::Arc;

use oss_coordinator::security::{Config, Who};

use crate::security_state::SecurityState;
use crate::sql_route::SqlGuard;

/// Whether stored user `principal` may run `action` on every one of `names`
/// with nothing filtered or hidden; a scope that filters or hides is refused.
pub(crate) fn whole(config: &Config, principal: &str, action: &str, names: &[&str]) -> bool {
    config
        .index_scope(Who::stored(principal), action, names)
        .is_some_and(|scope| scope.query.is_none() && scope.hidden.is_empty())
}

/// [`SqlGuard`] over the security snapshot for plugins' searches.
pub struct WholeIndexGuard {
    state: Arc<SecurityState>,
}

impl WholeIndexGuard {
    /// The guard a node uses: this one with security on, else none.
    pub(crate) fn for_node(state: Option<&Arc<SecurityState>>) -> Arc<dyn SqlGuard> {
        match state {
            Some(state) => Arc::new(Self::new(Arc::clone(state))),
            None => Arc::new(crate::sql_route::AllowAll),
        }
    }

    /// A guard reading roles from `state`.
    #[must_use]
    pub fn new(state: Arc<SecurityState>) -> Self {
        Self { state }
    }
}

impl SqlGuard for WholeIndexGuard {
    fn allow(
        &self,
        principal: Option<&oss_rest::Identity>,
        action: &str,
        names: &[&str],
    ) -> Result<(), String> {
        let (Some(principal), Ok(config)) = (principal, self.state.config()) else {
            return Err(String::new());
        };
        if whole(&config, principal.name(), action, names) {
            Ok(())
        } else {
            Err(String::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use oss_coordinator::security::{Config, Kind};
    use oss_doc::mapping::json::parse;

    use super::whole;

    const SEARCH: &str = "indices:data/read/search";

    /// A config where user `u` holds one role over `docs*` with `extra` keys.
    fn config(extra: &str) -> Config {
        let doc = |t: &str| parse(t.as_bytes()).expect("json");
        let mut c = Config::new();
        c.add(Kind::InternalUsers, "u", &doc(r#"{"hash":"x"}"#));
        c.add(
            Kind::Roles,
            "r",
            &doc(&format!(
                r#"{{"index_permissions":[{{"index_patterns":["docs*"],"allowed_actions":["read"]{extra}}}]}}"#
            )),
        );
        c.add(Kind::RolesMapping, "r", &doc(r#"{"users":["u"]}"#));
        c
    }

    /// The guard over a node's security state with only its administrator.
    fn guard() -> super::WholeIndexGuard {
        let store: std::sync::Arc<dyn oss_blob::BlobStore> =
            std::sync::Arc::new(oss_blob::Emulator::new(1 << 20, 1));
        let config = oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 32 << 20)
            .expect("pool");
        let budget = oss_mem::MemoryBudget::new(&config);
        let state = crate::security_state::SecurityState::new(
            &store,
            "",
            4096,
            1000,
            ("admin".to_owned(), "x".to_owned()),
            &budget,
            std::sync::Arc::new(|| 0),
        )
        .expect("state");
        super::WholeIndexGuard::new(std::sync::Arc::new(state))
    }

    #[test]
    fn the_guard_allows_the_administrator_and_refuses_no_one_and_a_stranger() {
        use crate::sql_route::SqlGuard;
        let g = guard();
        let admin = oss_rest::Identity::stored("admin".into());
        let stranger = oss_rest::Identity::stored("stranger".into());
        assert_eq!(g.allow(Some(&admin), SEARCH, &["docs1"]), Ok(()));
        assert!(g.allow(Some(&stranger), SEARCH, &["docs1"]).is_err());
        assert!(g.allow(None, SEARCH, &["docs1"]).is_err());
    }

    #[test]
    fn a_whole_grant_is_allowed_and_another_index_or_user_is_not() {
        let c = config("");
        assert!(whole(&c, "u", SEARCH, &["docs1"]));
        assert!(!whole(&c, "u", SEARCH, &["other"]));
        assert!(!whole(&c, "nobody", SEARCH, &["docs1"]));
    }

    #[test]
    fn a_grant_with_a_dls_query_or_hidden_fields_is_refused() {
        assert!(!whole(
            &config(r#","dls":"{\"term\":{\"owner\":\"u\"}}""#),
            "u",
            SEARCH,
            &["docs1"]
        ));
        assert!(!whole(
            &config(r#","fls":["~secret"]"#),
            "u",
            SEARCH,
            &["docs1"]
        ));
    }
}
