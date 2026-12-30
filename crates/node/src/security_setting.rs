//! Whether this node serves the security configuration API.

use oss_types::settings::{BoolSetting, Scope, Setting, StrSetting};

/// `serverless.security.enabled`: serve `/_plugins/_security/api/...`.
/// With it on, every request is authenticated and authorized against the
/// stored configuration. The node turns it on when an administrator is configured (`OSS_SECURITY_ADMIN_USER`), so no flag is needed; with none a node is open.
pub const SECURITY_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.security.enabled",
    false,
    Scope::Node,
    "Serve the security plugin's roles, role mapping, internal user, tenant and action group \
     management API over document sets in the object store.",
);

/// `serverless.security.multitenancy.enabled`: serve a private or named
/// Dashboards tenant its own saved-object index. Off, such a request is
/// refused 501 ([ADR 0180](../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).
pub const MULTITENANCY_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.security.multitenancy.enabled",
    true,
    Scope::Node,
    "Serve each Dashboards tenant selected with the securitytenant header its own saved-object \
     index, made on its first write. Off, a private or named tenant is refused.",
)
.dynamic();

/// `serverless.security.multitenancy.private_tenant_enabled`: a user's own
/// private tenant may be selected while multi-tenancy is on.
pub const PRIVATE_TENANT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.security.multitenancy.private_tenant_enabled",
    true,
    Scope::Node,
    "Let each user select a private tenant while multi-tenancy is on.",
)
.dynamic();

/// `serverless.system_indices.patterns`: the operator's system index patterns.
pub const SYSTEM_INDICES: StrSetting = StrSetting::new(
    "serverless.system_indices.patterns",
    "",
    Scope::Node,
    "Comma-separated index name patterns, with `*`, added to the stock plugins' system indices: \
     a caller that is not all_access may not name them, and a snapshot take or restore refuses \
     them. Empty adds none.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    SYSTEM_INDICES.setting(),
    SECURITY_ENABLED.setting(),
    MULTITENANCY_ENABLED.setting(),
    PRIVATE_TENANT_ENABLED.setting(),
];

pub mod knobs;
pub mod mirror;

/// The static administrator from its two variables: both or neither.
///
/// # Errors
///
/// A message when only one is set.
pub fn admin_pair(
    user: Option<String>,
    hash: Option<String>,
) -> Result<Option<(String, String)>, String> {
    match (user, hash) {
        (Some(user), Some(hash)) => Ok(Some((user, hash))),
        (None, None) => Ok(None),
        _ => Err("OSS_SECURITY_ADMIN_USER and OSS_SECURITY_ADMIN_HASH go together".to_owned()),
    }
}

#[cfg(feature = "writer")]
mod audit;
#[cfg(feature = "writer")]
pub mod dn;
#[cfg(feature = "writer")]
mod jwt;
#[cfg(feature = "writer")]
mod ldap;
#[cfg(feature = "writer")]
mod proxy;
#[cfg(feature = "writer")]
pub mod saml;
#[cfg(feature = "writer")]
pub use audit::{AuditSettings, Category, DEFAULT_QUEUE, MAX_QUEUE, read_audit};
#[cfg(feature = "writer")]
pub use jwt::{JwtSettings, Keys, Settings, read};
#[cfg(feature = "writer")]
pub use ldap::read_ldap;
#[cfg(feature = "writer")]
pub use proxy::{FrontSettings, MIN_SECRET_BYTES, ProxySettings, SecretDigest, read_front};
#[cfg(feature = "writer")]
pub use saml::{SamlBoot, read_saml_boot, saml_settings};
