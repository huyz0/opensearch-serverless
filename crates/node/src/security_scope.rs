//! What a role's document-level security puts on a read: the bridge between
//! the security snapshot and the search service
//! ([ADR 0095](../../../docs/adr/0095-document-level-security-filters-at-the-route-fail-closed.md)).

use std::sync::Arc;

use oss_rest::{Request, RestError};

use crate::search::scope::{ReadScope, ReadView};
use crate::security_authz::elements;
use crate::security_state::SecurityState;
use crate::security_who::who;

/// The action a filtered read is granted under.
const READ: &str = "indices:data/read/search";

/// A [`ReadScope`] over the security snapshot.
pub struct SecurityScope {
    state: Arc<SecurityState>,
    salt: Arc<str>,
}

/// The salt masked fields are keyed with when none is set: the stock plugin's default.
const DEFAULT_SALT: &str = "e1ukloTsQlOgPquJ";

impl SecurityScope {
    /// A scope reading roles from `state`.
    pub fn new(state: Arc<SecurityState>) -> Self {
        let salt = std::env::var("OSS_SECURITY_COMPLIANCE_SALT")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_SALT.to_owned());
        Self::with_salt(state, &salt)
    }

    /// A scope masking with `salt`.
    pub fn with_salt(state: Arc<SecurityState>, salt: &str) -> Self {
        Self {
            state,
            salt: Arc::from(salt),
        }
    }
}

fn refused() -> RestError {
    RestError::simple(
        403,
        format!("no permissions for [{READ}] with the document-level security applied"),
    )
}

impl ReadScope for SecurityScope {
    fn scope(&self, req: &Request<'_>) -> Result<Option<ReadView>, RestError> {
        let Some(identity) = req.identity() else {
            return Err(refused());
        };
        let Ok(config) = self.state.config() else {
            return Err(refused());
        };
        // The route's own check already named what it allowed; this is the
        // same names again, so a route never rests on one check.
        let Some(expression) = req.path_param("index") else {
            return Err(refused());
        };
        let Some(names) = elements(&expression) else {
            return Err(refused());
        };
        match config.index_scope(who(identity), READ, &names) {
            None => Err(refused()),
            Some(scope)
                if scope.query.is_none() && scope.hidden.is_empty() && scope.masked.is_empty() =>
            {
                Ok(None)
            }
            Some(scope) => Ok(Some(ReadView {
                query: scope.query,
                hidden: scope.hidden,
                masked: scope.masked,
                salt: Arc::clone(&self.salt),
            })),
        }
    }
}
