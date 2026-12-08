//! What a role's document-level security puts on a read: the bridge between
//! the security snapshot and the search service
//! ([ADR 0095](../../../docs/adr/0095-document-level-security-filters-at-the-route-fail-closed.md)).

use std::sync::Arc;

use oss_coordinator::security::Who;
use oss_rest::{Request, RestError};

use crate::search::scope::{ItemScope, ItemView, ReadScope, ReadView};
use crate::security_authz::elements;
use crate::security_state::SecurityState;
use crate::security_who::who;
use oss_coordinator::security::Config;

/// A [`ReadScope`] over the security snapshot.
pub struct SecurityScope {
    state: Arc<SecurityState>,
    system: crate::security_authz::SystemGuard,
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
            system: crate::security_authz::SystemGuard::default(),
            salt: Arc::from(salt),
        }
    }

    /// The same scope, also refusing the system indices `guard` names.
    #[must_use]
    pub fn with_system(mut self, guard: crate::security_authz::SystemGuard) -> Self {
        self.system = guard;
        self
    }
}

fn refused(action: &str) -> RestError {
    RestError::simple(
        403,
        format!("no permissions for [{action}] with the document-level security applied"),
    )
}

/// The route's own `403` for `action`, as the stock plugin words it.
fn stock_denied(state: &SecurityState, req: &Request<'_>, action: &str) -> RestError {
    let (Some(identity), Ok(config)) = (req.identity(), state.config()) else {
        return refused(action);
    };
    let reason = oss_coordinator::security::forbidden_reason(&config, who(identity), action);
    RestError::exception(403, oss_rest::Exception::new("security_exception", reason))
}

/// The view a scope carries, or none when it carries nothing.
fn view_of(scope: oss_coordinator::security::Scope, salt: &Arc<str>) -> Option<ReadView> {
    if scope.query.is_none()
        && scope.include.is_empty()
        && scope.hidden.is_empty()
        && scope.masked.is_empty()
    {
        return None;
    }
    Some(ReadView {
        query: scope.query,
        include: scope.include,
        hidden: scope.hidden,
        masked: scope.masked,
        salt: Arc::clone(salt),
    })
}

/// The items of one multi-request under the policy snapshot, identity and
/// tenant the request began with.
struct Items {
    config: Arc<Config>,
    system: crate::security_authz::SystemGuard,
    name: String,
    token: Option<Vec<String>>,
    attributes: Vec<(Box<str>, Box<str>)>,
    permissions: Option<oss_rest::Permissions>,
    action: &'static str,
    salt: Arc<str>,
}

impl Items {
    /// Whether the caller may read `name` at all, as the item would.
    fn reads(&self, user: Who<'_>, name: &[&str]) -> bool {
        !self.system.refuses(&self.config, user, name)
            && self.config.index_scope(user, self.action, name).is_some()
    }
}

impl ItemScope for Items {
    fn scope(&self, names: &[&str]) -> Result<ItemView, RestError> {
        let user = match &self.token {
            Some(roles) => Who::token(&self.name, roles),
            None => Who::stored(&self.name),
        }
        .with_attributes(&self.attributes);
        let user = match self.permissions.as_ref().and_then(|p| p.get()) {
            Some(role) => user.with_permissions(role),
            None => user,
        };
        let names = names
            .iter()
            .map(|n| elements(n))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refused(self.action))?
            .concat();
        // With the configuration's `do_not_fail_on_forbidden`, a list drops
        // the names the caller may not read and reads the rest.
        let mut only = None;
        let kept: Vec<&str>;
        let names = if names.len() > 1
            && crate::security_authz::SystemGuard::drops_forbidden(&self.config)
        {
            kept = names
                .iter()
                .copied()
                .filter(|n| self.reads(user, &[n]))
                .collect();
            if kept.len() < names.len() {
                // ALLOC: one item's names, at most MAX_ELEMENTS of them.
                only = Some(kept.join(","));
            }
            if kept.is_empty() {
                return if crate::security_authz::SystemGuard::empty_when_none_left(&self.config) {
                    Ok(ItemView { view: None, only })
                } else {
                    Err(refused(self.action))
                };
            }
            &kept
        } else {
            &names
        };
        if self.system.refuses(&self.config, user, names) {
            return Err(refused(self.action));
        }
        match self.config.index_scope(user, self.action, names) {
            None => Err(refused(self.action)),
            Some(scope) => Ok(ItemView {
                view: view_of(scope, &self.salt),
                only,
            }),
        }
    }
}

impl ReadScope for SecurityScope {
    fn deferred(&self, req: &Request<'_>, action: &'static str) -> bool {
        let (Some(identity), Ok(config), Some(name)) =
            (req.identity(), self.state.config(), req.path_param("index"))
        else {
            return false;
        };
        let user = who(identity);
        let plain = !name.is_empty() && !name.contains(['*', '?', ',']) && name != "_all";
        plain
            && !self.system.refuses(&config, user, &[&name])
            && config.index_scope(user, action, &[&name]).is_none()
    }

    fn denied(&self, req: &Request<'_>, action: &'static str) -> RestError {
        stock_denied(&self.state, req, action)
    }

    fn kept_names(
        &self,
        req: &Request<'_>,
        action: &'static str,
    ) -> Result<Option<String>, RestError> {
        let (Some(identity), Ok(config)) = (req.identity(), self.state.config()) else {
            return Err(refused(action));
        };
        if !crate::security_authz::SystemGuard::drops_forbidden(&config)
            || action != "indices:data/read/search"
        {
            return Ok(None);
        }
        let Some(names) = req
            .path_param("index")
            .and_then(|e| elements(&e).map(|n| n.len()))
        else {
            return Ok(None);
        };
        if names < 2 {
            return Ok(None);
        }
        let expression = req.path_param("index").ok_or_else(|| refused(action))?;
        let all = elements(&expression).ok_or_else(|| refused(action))?;
        let user = who(identity);
        let kept: Vec<&str> = all
            .iter()
            .copied()
            .filter(|n| {
                !self.system.refuses(&config, user, &[n])
                    && config.index_scope(user, action, &[n]).is_some()
            })
            .collect();
        if kept.is_empty() {
            return Err(refused(action));
        }
        // ALLOC: one request's names, at most MAX_ELEMENTS of them.
        Ok((kept.len() < all.len()).then(|| kept.join(",")))
    }

    fn items(
        &self,
        req: &Request<'_>,
        action: &'static str,
    ) -> Result<Box<dyn ItemScope>, RestError> {
        let identity = req.identity().ok_or_else(|| refused(action))?;
        let config = self.state.config().map_err(|_| refused(action))?;
        let user = who(identity);
        if crate::security_tenant::access(&config, user, req.tenant(), self.state.tenancy())
            .is_err()
        {
            return Err(refused(action));
        }
        Ok(Box::new(Items {
            config,
            system: self.system.clone(),
            name: identity.name().to_owned(),
            token: identity.token_roles().map(<[String]>::to_vec),
            attributes: identity.attributes().to_vec(),
            permissions: identity.permissions().cloned(),
            action,
            salt: Arc::clone(&self.salt),
        }))
    }

    fn scope(
        &self,
        req: &Request<'_>,
        action: &'static str,
    ) -> Result<Option<ReadView>, RestError> {
        let Some(identity) = req.identity() else {
            return Err(refused(action));
        };
        let Ok(config) = self.state.config() else {
            return Err(refused(action));
        };
        let user = who(identity);
        // A policy can change after route authorization. This same snapshot
        // must allow both the selected tenant and the index's read scope.
        if crate::security_tenant::access(&config, user, req.tenant(), self.state.tenancy())
            .is_err()
        {
            return Err(refused(action));
        }
        // The route's own check already named what it allowed; this is the
        // same names again, so a route never rests on one check.
        let Some(expression) = req.path_param("index") else {
            return Err(refused(action));
        };
        let Some(names) = elements(&expression) else {
            return Err(refused(action));
        };
        if self.system.refuses(&config, user, &names) {
            return Err(refused(action));
        }
        let scope = config.index_scope(user, action, &names).or_else(|| {
            // An alias resolved to one index: a grant on the alias name reaches
            // it, as ADR 0051 holds; a grant on neither is refused.
            let alias = elements(req.resolved_from()?)?;
            if self.system.refuses(&config, user, &alias) {
                return None;
            }
            config.index_scope(user, action, &alias)
        });
        match scope {
            // A name that was resolved first is refused as the route would have refused it.
            None if req.resolved_from().is_some() => Err(stock_denied(&self.state, req, action)),
            None => Err(refused(action)),
            Some(scope) => Ok(view_of(scope, &self.salt)),
        }
    }
}
