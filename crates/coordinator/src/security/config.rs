//! The security configuration a node holds: the users, role mappings and
//! tenants read from the five document sets, and which roles a user has.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use oss_doc::mapping::json::Json;

use super::Kind;
use super::authz::{Authz, Filter, Held, Role, Scope};
use super::source::{Lookup, LookupError, Source};
use super::stored_audit::StoredAudit;
use super::stored_config::StoredConfig;
use super::substitute::substitute;

/// The built-in role a static administrator holds.
pub const ALL_ACCESS: &str = "all_access";

/// Who a request acts as: a name, and for a token-authenticated request the
/// backend roles its token carried. A token identity takes its roles only
/// from those, never from a stored user of the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Who<'a> {
    /// The user's name.
    pub name: &'a str,
    /// The token's backend roles; `None` for a stored user.
    pub token: Option<&'a [String]>,
    /// The role an API token carries of its own, held in addition to the roles its backend
    /// roles map to.
    pub permissions: Option<&'a Role>,
    /// The attributes the identity carries (`attr.proxy.*`, ...), as the
    /// request's authentication named them.
    pub attributes: &'a [(Box<str>, Box<str>)],
}

impl<'a> Who<'a> {
    /// A stored user.
    pub fn stored(name: &'a str) -> Self {
        Self {
            name,
            token: None,
            attributes: &[],
            permissions: None,
        }
    }

    /// A user a token vouched for, holding `backend_roles`.
    pub fn token(name: &'a str, backend_roles: &'a [String]) -> Self {
        Self {
            name,
            token: Some(backend_roles),
            attributes: &[],
            permissions: None,
        }
    }

    /// The same user holding `permissions` as a role of its own.
    pub fn with_permissions(self, permissions: &'a Role) -> Self {
        Self {
            permissions: Some(permissions),
            ..self
        }
    }

    /// The same user carrying `attributes`.
    pub fn with_attributes(self, attributes: &'a [(Box<str>, Box<str>)]) -> Self {
        Self { attributes, ..self }
    }
}

impl<'a> From<&'a str> for Who<'a> {
    fn from(name: &'a str) -> Self {
        Self::stored(name)
    }
}

/// An internal user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct User {
    /// The bcrypt hash of the password.
    pub hash: String,
    /// The user's backend roles.
    pub backend_roles: Vec<String>,
    /// Roles the user holds directly (`opendistro_security_roles`).
    pub roles: Vec<String>,
    /// Names of the user's attributes.
    pub attributes: Vec<String>,
    /// The attributes whose value is a string, number or boolean, as text
    /// (`${attr.internal.<name>}` in a query).
    pub values: Vec<(String, String)>,
}

/// Who a role is granted to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mapping {
    /// User names (`*` is every user).
    pub users: Vec<String>,
    /// Backend roles, any one of which grants the role.
    pub backend_roles: Vec<String>,
    /// Backend roles, all of which are needed.
    pub and_backend_roles: Vec<String>,
}

/// Everything authentication reads, as of one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    users: BTreeMap<String, User>,
    mappings: BTreeMap<String, Mapping>,
    pub(super) tenants: Vec<String>,
    admin: Option<String>,
    pub(super) authz: Authz,
    stored: StoredConfig,
    audit: Option<StoredAudit>,
    tokens: BTreeMap<String, super::ApiToken>,
    admin_roles: Option<Vec<String>>,
    source: Source,
    pub(super) tenant_source: Source,
    /// Roles whose holder gets no role: a fail-closed stand-in for what is not evaluated here.
    refused_roles: BTreeSet<String>,
}

fn strings(doc: &Json, key: &str) -> Vec<String> {
    match doc.get(key) {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            .collect(),
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        _ => Vec::new(),
    }
}

impl Config {
    /// An empty configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes `name` the static administrator, holding [`ALL_ACCESS`] with
    /// the password that hashes to `hash`, in place of any stored user of
    /// that name.
    #[must_use]
    pub fn with_admin(mut self, name: &str, hash: &str) -> Self {
        self.users.insert(
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            name.to_owned(),
            User {
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                hash: hash.to_owned(),
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                backend_roles: vec!["admin".to_owned()],
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                roles: vec![ALL_ACCESS.to_owned()],
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                attributes: Vec::new(),
                values: Vec::new(),
            },
        );
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        self.admin = Some(name.to_owned());
        self
    }

    /// Adds one stored document; a kind authentication does not read is
    /// ignored, and so is a user the static administrator shadows.
    pub fn add(&mut self, kind: Kind, name: &str, doc: &Json) {
        match kind {
            Kind::InternalUsers if self.admin.as_deref() != Some(name) => {
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                self.users.insert(name.to_owned(), User::from_doc(doc));
            }
            Kind::RolesMapping => {
                self.mappings.insert(
                    // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                    name.to_owned(),
                    Mapping {
                        users: strings(doc, "users"),
                        backend_roles: strings(doc, "backend_roles"),
                        and_backend_roles: strings(doc, "and_backend_roles"),
                    },
                );
            }
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            Kind::Tenants => self.tenants.push(name.to_owned()),
            Kind::Roles => self.authz.add_role(name, doc),
            Kind::ActionGroups => self.authz.add_group(name, doc),
            Kind::InternalUsers => {}
        }
    }

    /// Puts the stored `securityconfig` in force.
    #[must_use]
    pub fn with_stored(mut self, stored: StoredConfig) -> Self {
        self.stored = stored;
        self
    }

    /// Puts the stored audit configuration in force.
    #[must_use]
    pub fn with_audit(mut self, audit: Option<StoredAudit>) -> Self {
        self.audit = audit;
        self
    }

    /// Adds the API token a stored document holds; a document that does not
    /// check adds none.
    pub fn add_token(&mut self, bytes: &[u8]) {
        if let Some(token) = super::ApiToken::from_stored(bytes) {
            self.tokens.insert(token.id.clone(), token);
        }
    }

    /// The API token `id`, if one is stored.
    pub fn api_token(&self, id: &str) -> Option<&super::ApiToken> {
        self.tokens.get(id)
    }

    /// The stored API tokens, in no order.
    pub fn api_tokens(&self) -> impl Iterator<Item = &super::ApiToken> {
        self.tokens.values()
    }

    /// The stored audit configuration, if one is stored.
    pub fn audit(&self) -> Option<&StoredAudit> {
        self.audit.as_ref()
    }

    /// The stored `securityconfig`; empty when none is stored.
    pub fn stored(&self) -> &StoredConfig {
        &self.stored
    }

    /// Limits management-API access to these roles (the cluster setting
    /// `plugins.security.restapi.roles_enabled`) in place of `all_access`.
    /// The static administrator keeps access whatever is listed.
    #[must_use]
    pub fn with_admin_roles(mut self, roles: Option<Vec<String>>) -> Self {
        self.admin_roles = roles;
        self
    }

    /// Whether holding `roles` opens the management API: `all_access`, or
    /// any role the cluster setting lists.
    pub fn grants_admin(&self, roles: &[String]) -> bool {
        roles.iter().any(|r| {
            r == ALL_ACCESS
                || self
                    .admin_roles
                    .as_ref()
                    .is_some_and(|listed| listed.iter().any(|l| l == r))
        })
    }

    /// The user `name`, if there is one: held in the snapshot, or read by
    /// name from a moved set. A user that could not be read is none.
    pub fn user(&self, name: &str) -> Option<Cow<'_, User>> {
        self.user_checked(name).ok().flatten()
    }

    /// As [`Config::user`], telling a user that is not there from one that
    /// could not be looked up, which is never an answer either way.
    ///
    /// # Errors
    ///
    /// [`LookupError`].
    pub fn user_checked(&self, name: &str) -> Result<Option<Cow<'_, User>>, LookupError> {
        if let Some(user) = self.users.get(name) {
            return Ok(Some(Cow::Borrowed(user)));
        }
        match self.source.lookup(name) {
            Lookup::Found(user) => Ok(Some(Cow::Owned(user))),
            Lookup::Absent => Ok(None),
            Lookup::Failed(e) => Err(e),
        }
    }

    /// Reads users the snapshot does not hold from `source`.
    #[must_use]
    pub fn with_source(mut self, source: Source) -> Self {
        self.source = source;
        self
    }

    /// Whether `who` is the static administrator. A token identity never is.
    pub fn is_admin<'a>(&self, who: impl Into<Who<'a>>) -> bool {
        let who = who.into();
        who.token.is_none() && self.admin.as_deref() == Some(who.name)
    }

    /// The backend roles of `who`: the token's for a token identity, the
    /// stored user's otherwise.
    pub fn backend_roles_of<'a>(&'a self, who: impl Into<Who<'a>>) -> Cow<'a, [String]> {
        let who = who.into();
        match who.token {
            Some(roles) => Cow::Borrowed(roles),
            None => match self.user(who.name) {
                Some(Cow::Borrowed(u)) => Cow::Borrowed(u.backend_roles.as_slice()),
                Some(Cow::Owned(u)) => Cow::Owned(u.backend_roles),
                None => Cow::Borrowed(&[]),
            },
        }
    }

    /// The roles `who` holds, sorted: for a stored user its own, and those
    /// of every mapping that names it, one of its backend roles, or all of
    /// the mapping's `and_backend_roles`; for a token identity only the
    /// mappings of its backend roles (a mapping's `users` list never
    /// applies to a token).
    pub fn roles_of<'a>(&self, who: impl Into<Who<'a>>) -> Vec<String> {
        let who = who.into();
        let user = self.user(who.name);
        if who.token.is_none() && user.is_none() {
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            return Vec::new();
        }
        let backend = self.backend_roles_of(who);
        let has = |role: &String| backend.contains(role) || (role == "*" && !backend.is_empty());
        let mut roles = match (who.token, user) {
            (None, Some(u)) => u.roles.clone(),
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            _ => Vec::new(),
        };
        for (role, m) in &self.mappings {
            let by_name = who.token.is_none() && m.users.iter().any(|u| u == who.name || u == "*");
            let by_backend = m.backend_roles.iter().any(has);
            let by_all = !m.and_backend_roles.is_empty()
                && m.and_backend_roles.iter().all(|r| backend.contains(r));
            if by_name || by_backend || by_all {
                roles.push(role.clone());
            }
        }
        roles.sort();
        roles.dedup();
        if roles.iter().any(|r| self.refused_roles.contains(r)) {
            roles.clear();
        }
        roles
    }
    /// Gives a holder of any of `roles` no role at all, whatever else maps to them.
    #[must_use]
    pub fn with_refused_roles(mut self, roles: BTreeSet<String>) -> Self {
        self.refused_roles = roles;
        self
    }

    /// Whether `who` holds what `all_access` holds.
    pub fn all_access<'a>(&self, who: impl Into<Who<'a>>) -> bool {
        let who = who.into();
        self.authz
            .all_access(Held::new(&self.roles_of(who), who.permissions))
    }

    /// Whether `who` may take the cluster-level `action`.
    pub fn cluster_allows<'a>(&self, who: impl Into<Who<'a>>, action: &str) -> bool {
        let who = who.into();
        self.authz
            .cluster_allows(Held::new(&self.roles_of(who), who.permissions), action)
    }

    /// Whether `who` may take `action` on every one of `indices` (none
    /// meaning all of them).
    pub fn indices_allow<'a>(
        &self,
        who: impl Into<Who<'a>>,
        action: &str,
        indices: &[&str],
    ) -> bool {
        let who = who.into();
        self.authz.indices_allow(
            Held::new(&self.roles_of(who), who.permissions),
            who.name,
            action,
            indices,
        )
    }

    /// Whether `who` holds `action` on some index pattern.
    pub fn grants_anywhere<'a>(&self, who: impl Into<Who<'a>>, action: &str) -> bool {
        let who = who.into();
        self.authz
            .grants_anywhere(Held::new(&self.roles_of(who), who.permissions), action)
    }

    /// The filter a read of `indices` by `who` carries (document-level
    /// security): none, a query to AND onto the request's, or a refusal.
    pub fn index_filter<'a>(
        &self,
        who: impl Into<Who<'a>>,
        action: &str,
        indices: &[&str],
    ) -> Filter {
        let who = who.into();
        let backend = self.backend_roles_of(who);
        self.authz.index_filter(
            Held::new(&self.roles_of(who), who.permissions),
            who.name,
            action,
            indices,
            &|template| substitute(template, who.name, &backend, &|n| self.attribute_of(who, n)),
        )
    }

    /// What a read of `indices` by `who` carries: the query to AND onto the
    /// request's and the fields to hide, or `None` when it is refused.
    pub fn index_scope<'a>(
        &self,
        who: impl Into<Who<'a>>,
        action: &str,
        indices: &[&str],
    ) -> Option<Scope> {
        let who = who.into();
        let backend = self.backend_roles_of(who);
        self.authz.index_scope(
            Held::new(&self.roles_of(who), who.permissions),
            who.name,
            action,
            indices,
            &|template| substitute(template, who.name, &backend, &|n| self.attribute_of(who, n)),
        )
    }

    /// The value of attribute `name` for `who`: `attr.internal.<n>` from the stored user
    /// (never for a token identity), any other from what the identity carries.
    fn attribute_of(&self, who: Who<'_>, name: &str) -> Option<String> {
        if let Some(key) = name.strip_prefix("attr.internal.") {
            if who.token.is_some() {
                return None;
            }
            let user = self.user(who.name)?;
            return user
                .values
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone());
        }
        who.attributes
            .iter()
            .find(|(k, _)| &**k == name)
            // ALLOC: one attribute value, bounded by the identity limit.
            .map(|(_, v)| v.to_string())
    }

    /// The tenants `name` can use: its own private one, and for the
    /// administrator the global, admin and every stored tenant too.
    pub fn tenants_of<'a>(&self, who: impl Into<Who<'a>>) -> Vec<String> {
        let who = who.into();
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        let mut tenants = vec![who.name.to_owned()];
        if self.is_admin(who) {
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            tenants.extend(["global_tenant".to_owned(), "admin_tenant".to_owned()]);
            tenants.extend(self.tenants.iter().cloned());
        }
        tenants.sort();
        tenants.dedup();
        tenants
    }

    /// The tenants `who` may work in, each with whether it is writable,
    /// sorted by name: the administrator holds every stored tenant and the
    /// global and admin ones, writable; everyone holds their own private
    /// tenant, writable, and what their roles' tenant permissions grant.
    pub fn tenant_access<'a>(&self, who: impl Into<Who<'a>>) -> Vec<(String, bool)> {
        let who = who.into();
        // ALLOC: one request's candidates, at most the stored tenants.
        let mut names: Vec<&str> = self.tenants.iter().map(String::as_str).collect();
        names.extend(["global_tenant", "admin_tenant"]);
        let mut access: BTreeMap<String, bool> = if self.is_admin(who) {
            // ALLOC: one request's tenant set, at most the stored tenants.
            names.iter().map(|n| ((*n).to_owned(), true)).collect()
        } else {
            self.authz
                .tenants_granted(Held::new(&self.roles_of(who), who.permissions), &names)
        };
        // ALLOC: one request's tenant name.
        access.insert(who.name.to_owned(), true);
        access.into_iter().collect()
    }

    /// The explicit shared global grant, independent of the private tenant's
    /// name. A user named `global_tenant` does not acquire or upgrade it merely
    /// by holding its own private tenant.
    pub fn global_tenant_access<'a>(&self, who: impl Into<Who<'a>>) -> Option<bool> {
        let who = who.into();
        if self.is_admin(who) {
            return Some(true);
        }
        self.authz
            .tenants_granted(
                Held::new(&self.roles_of(who), who.permissions),
                &["global_tenant"],
            )
            .get("global_tenant")
            .copied()
    }
}
