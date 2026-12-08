//! The security configuration the management API stores and answers: five
//! kinds of named document, each validated as the stock security plugin
//! 3.10.0 validates it and rendered as it renders it.
//!
//! The expected answers are `fixtures/compat/security/`, recorded from the
//! real plugin. A document is stored as the request sent it, once valid
//! (an internal user's `password` replaced by its `hash` by the caller); the
//! defaults the plugin adds on a read are added when it is rendered.
//! Decisions of authentication and authorization live in sibling modules.

mod account;
mod authn;
mod authz;
mod builtin;
mod compliance;
mod config;
mod info;
mod jwt;
mod patch;
mod render;
mod role_within;
mod schema;
mod source;
mod stored_audit;
mod stored_config;
mod stored_kerberos;
mod substitute;
mod tenant_held;
mod tokens;
mod validate;

pub use account::{
    account, account_has_no_password, account_reserved, password_change, wrong_current,
};
pub use authn::{
    MAX_HEADER_BYTES, authinfo, authinfo_from, authinfo_in, basic, forbidden, forbidden_reason,
};
pub use authz::{
    Authz, Filter, Held, IndexPermission, MAX_FILTER_BYTES, Role, Scope, TenantPermission,
};
use builtin::DATA as BUILTIN_DATA;
pub use builtin::{Builtin, builtin, builtins, protection, read_builtin};
pub use compliance::{AUDIT_INDEX_PREFIX, Compliance, Kind as ComplianceKind, glob};
pub use config::{ALL_ACCESS, Config, Mapping, User, Who};
pub use info::{
    LdapView, access_denied, cache_flushed, permissionsinfo, securityconfig, securityconfig_ldap,
    securityconfig_openid,
};
pub use jwt::{
    Claims, MAX_ROLE_BYTES, MAX_ROLES, MAX_TOKEN_BYTES, Rules, admissible, claims, header_alg,
    header_parts,
};
pub use patch::{
    Op, apply_ops, bulk_updated, no_updates, parse_ops, patch_document, plan_bulk, plan_put,
    resources_updated,
};
pub use render::{MAX_LIST_BYTES, deleted, missing, render, render_list, saved};
pub use source::{Lookup, LookupError, Source, UserSource};
pub use stored_audit::{CATEGORIES, MAX_AUDIT_BYTES, StoredAudit};
pub use stored_config::{Domain, DomainKind, MAX_CONFIG_BYTES, StoredConfig};
pub use tokens::{
    ApiToken, DOC_PREFIX, Lists, MAX_API_TOKENS, MAX_REQUEST_BYTES, NewToken, doc_name,
    parse_request, valid_id,
};
pub use validate::{
    MIN_PASSWORD_CHARS, needs_credentials, password_ok, validate, weak_password, with_hash,
};

/// Which kind of document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A role: cluster, index and tenant permissions.
    Roles,
    /// A role mapping: users, backend roles and hosts a role is granted to.
    RolesMapping,
    /// An internal user: a password hash, backend roles and attributes.
    InternalUsers,
    /// A tenant.
    Tenants,
    /// An action group: a named set of actions.
    ActionGroups,
}

impl Kind {
    /// Every kind, in the order the API lists them.
    pub const ALL: [Self; 5] = [
        Self::Roles,
        Self::RolesMapping,
        Self::InternalUsers,
        Self::Tenants,
        Self::ActionGroups,
    ];

    /// The path segment of the kind's API: `roles`, `rolesmapping`, ...
    pub const fn segment(self) -> &'static str {
        match self {
            Self::Roles => "roles",
            Self::RolesMapping => "rolesmapping",
            Self::InternalUsers => "internalusers",
            Self::Tenants => "tenants",
            Self::ActionGroups => "actiongroups",
        }
    }

    /// How the plugin names one document of the kind in its messages.
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Roles => "role",
            Self::RolesMapping => "rolesmapping",
            Self::InternalUsers => "user",
            Self::Tenants => "tenant",
            Self::ActionGroups => "actiongroup",
        }
    }
}

/// An answer to a management request: a status and a JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The HTTP status.
    pub status: u16,
    /// The JSON body.
    pub body: String,
}
