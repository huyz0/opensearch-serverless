//! The security knobs that were `OSS_SECURITY_*` variables and are persisted cluster settings
//! now (ADR 0191). Each is read once from the cluster register at node start and is writable
//! only by the security administrator, because a directory address or a token issuer names who
//! every node trusts. Secrets (the static administrator's hash, signing keys, the proxy
//! secret, the LDAP bind password, token and exchange keys, the keytab and the compliance
//! salt) and node-local paths (the LDAP CA file, the audit file) stay in the environment.

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting, StrSetting};

/// The prefix of the authentication domains' settings.
pub const AUTHN_PREFIX: &str = "serverless.security.authn.";
/// The prefix of the audit log's node settings.
pub const AUDIT_PREFIX: &str = "serverless.security.audit.";

/// Whether `key` is one of these settings: written by the security administrator only.
#[must_use]
pub fn is_knob(key: &str) -> bool {
    key.starts_with(AUTHN_PREFIX) || key.starts_with(AUDIT_PREFIX) || key == REFRESH_MILLIS.key()
}

macro_rules! text {
    ($name:ident, $key:literal, $doc:literal) => {
        #[doc = $doc]
        pub const $name: StrSetting = StrSetting::new($key, "", Scope::Node, $doc);
    };
}
macro_rules! text_or {
    ($name:ident, $key:literal, $default:literal, $doc:literal) => {
        #[doc = $doc]
        pub const $name: StrSetting = StrSetting::new($key, $default, Scope::Node, $doc);
    };
}
macro_rules! flag {
    ($name:ident, $key:literal, $default:literal, $doc:literal) => {
        #[doc = $doc]
        pub const $name: BoolSetting = BoolSetting::new($key, $default, Scope::Node, $doc);
    };
}
macro_rules! number {
    ($name:ident, $key:literal, $default:literal, $min:literal, $max:literal, $doc:literal) => {
        #[doc = $doc]
        pub const $name: IntSetting =
            IntSetting::new($key, $default, $min, $max, Scope::Node, $doc);
    };
}

text!(
    JWT_PUBLIC_KEY,
    "serverless.security.authn.jwt.public_key",
    "PEM public keys (RSA, P-256 or P-384) that verify a token. Read at start."
);
text!(
    JWT_HEADER,
    "serverless.security.authn.jwt.header",
    "The header a token is read from, besides Authorization. Read at start."
);
text!(
    JWT_URL_PARAMETER,
    "serverless.security.authn.jwt.url_parameter",
    "The URL parameter a token may be read from. Needs require_exp. Read at start."
);
text!(
    JWT_SUBJECT_KEY,
    "serverless.security.authn.jwt.subject_key",
    "The claim naming the user; empty is `sub`. Read at start."
);
text!(
    JWT_ROLES_KEY,
    "serverless.security.authn.jwt.roles_key",
    "The claim holding the backend roles. Read at start."
);
text!(
    JWT_ISSUER,
    "serverless.security.authn.jwt.issuer",
    "The issuer a token must name; empty accepts any. Read at start."
);
text!(
    JWT_AUDIENCE,
    "serverless.security.authn.jwt.audience",
    "The audience a token must name; empty accepts any. Read at start."
);
text!(
    JWT_MAX_LIFETIME,
    "serverless.security.authn.jwt.max_lifetime_seconds",
    "The longest a token may live (exp minus iat), in seconds; empty is no limit. Read at start."
);
text!(
    JWT_REQUIRE_EXP,
    "serverless.security.authn.jwt.require_exp",
    "`true` (the default when empty) or `false`: whether a token must carry exp. Read at start."
);
number!(
    JWT_SKEW,
    "serverless.security.authn.jwt.skew_seconds",
    30,
    0,
    3600,
    "Clock skew a token's times may have, in seconds. Read at start."
);

text!(
    OIDC_URL,
    "serverless.security.authn.oidc.url",
    "The OpenID Connect provider's discovery URL (https, or http to loopback). Read at start."
);
text!(
    OIDC_JWKS_URI,
    "serverless.security.authn.oidc.jwks_uri",
    "The key set address, when the provider's discovery names none. Read at start."
);
text!(
    OIDC_AUDIENCE,
    "serverless.security.authn.oidc.audience",
    "The client id a token must name. Read at start."
);
flag!(
    OIDC_AUDIENCE_ANY,
    "serverless.security.authn.oidc.audience_any",
    false,
    "Accept a token of any audience. Read at start."
);
text!(
    OIDC_SUBJECT_KEY,
    "serverless.security.authn.oidc.subject_key",
    "The claim naming the user; empty is `sub`. Read at start."
);
text!(
    OIDC_ROLES_KEY,
    "serverless.security.authn.oidc.roles_key",
    "The claim holding the backend roles. Read at start."
);
number!(
    OIDC_SKEW,
    "serverless.security.authn.oidc.skew_seconds",
    30,
    0,
    3600,
    "Clock skew a token's times may have, in seconds. Read at start."
);
number!(
    OIDC_REFRESH,
    "serverless.security.authn.oidc.refresh_seconds",
    600,
    30,
    86_400,
    "How often the provider's keys are fetched again, in seconds. Read at start."
);

text!(
    LDAP_URL,
    "serverless.security.authn.ldap.url",
    "ldaps://host:port (or ldap:// to loopback), comma-separated for failover; empty turns the domain off. Read at start."
);
flag!(
    LDAP_STARTTLS,
    "serverless.security.authn.ldap.starttls",
    false,
    "Upgrade an ldap:// connection with StartTLS. Read at start."
);
number!(
    LDAP_NESTED_DEPTH,
    "serverless.security.authn.ldap.nested_depth",
    0,
    0,
    8,
    "How many levels of nested groups are followed. Read at start."
);
text!(
    LDAP_USER_BASE,
    "serverless.security.authn.ldap.user_base",
    "The subtree users are searched in; required with the URL. Read at start."
);
text!(
    LDAP_BIND_DN,
    "serverless.security.authn.ldap.bind_dn",
    "The service account that searches; its password stays in OSS_SECURITY_LDAP_BIND_PASSWORD. Read at start."
);
text!(
    LDAP_USER_SEARCH,
    "serverless.security.authn.ldap.user_search",
    "The user filter, with {0} for the name; empty is `(uid={0})`. Read at start."
);
text!(
    LDAP_USERNAME_ATTRIBUTE,
    "serverless.security.authn.ldap.username_attribute",
    "The attribute that names the user; empty is `uid`. Read at start."
);
text!(
    LDAP_ROLE_BASE,
    "serverless.security.authn.ldap.role_base",
    "The subtree groups are searched in. Read at start."
);
text!(
    LDAP_ROLE_SEARCH,
    "serverless.security.authn.ldap.role_search",
    "The group filter, with {0} for the user's DN; empty is `(member={0})`. Read at start."
);
text!(
    LDAP_ROLE_NAME,
    "serverless.security.authn.ldap.role_name",
    "The group attribute that names the role; empty is `cn`. Read at start."
);
text!(
    LDAP_USER_ROLE_ATTRIBUTE,
    "serverless.security.authn.ldap.user_role_attribute",
    "A user attribute that lists group DNs. Read at start."
);
text!(
    LDAP_AUTHZ_DOMAINS,
    "serverless.security.authn.ldap.authz.domains",
    "Domains (jwt, openid, proxy, cert) whose users get their roles from the directory; needs bind_dn. Read at start."
);
number!(
    LDAP_AUTHZ_TTL,
    "serverless.security.authn.ldap.authz.ttl_seconds",
    3600,
    60,
    86_400,
    "How long a directory role lookup is kept, in seconds. Read at start."
);
text!(
    LDAP_AUTHZ_SKIP_USERS,
    "serverless.security.authn.ldap.authz.skip_users",
    "Comma-separated names that get no directory roles. Read at start."
);

text_or!(
    PROXY_USER_HEADER,
    "serverless.security.authn.proxy.user_header",
    "x-proxy-user",
    "The header a trusted proxy names the user in. Read at start."
);
text_or!(
    PROXY_ROLES_HEADER,
    "serverless.security.authn.proxy.roles_header",
    "x-proxy-roles",
    "The header a trusted proxy lists backend roles in. Read at start."
);
text_or!(
    PROXY_ROLES_SEPARATOR,
    "serverless.security.authn.proxy.roles_separator",
    ",",
    "The separator of the roles header. Read at start."
);
text!(
    PROXY_ATTR_PREFIX,
    "serverless.security.authn.proxy.attr_prefix",
    "The header prefix whose headers become user attributes. Read at start."
);
text!(
    PROXY_SUBJECTS,
    "serverless.security.authn.proxy.subjects",
    "Comma-separated subjects of the client certificates a trusted proxy presents. Read at start."
);
flag!(
    ANONYMOUS_AUTH,
    "serverless.security.authn.anonymous",
    false,
    "Let a request without credentials in as an anonymous user. Read at start."
);
text!(
    CLIENTCERT_USERNAME_ATTRIBUTE,
    "serverless.security.authn.clientcert.username_attribute",
    "The subject attribute a verified certificate's name is read from (`CN`), or `DN` for the whole subject. Read at start."
);

text!(
    AUDIT_CATEGORIES,
    "serverless.security.audit.categories",
    "Comma-separated categories written to the audit log, or NONE; empty is FAILED_LOGIN and MISSING_PRIVILEGES. Read at start."
);
/// `serverless.security.audit.queue_size`: dynamic, a node follows it at once.
pub const AUDIT_QUEUE: IntSetting = IntSetting::new(
    "serverless.security.audit.queue_size",
    4096,
    1,
    16_384,
    Scope::Node,
    "How many audit events may wait for the sink. Applies to the next event.",
)
.dynamic();

/// `serverless.security.refresh_millis`: dynamic, a node follows it at once.
pub const REFRESH_MILLIS: IntSetting = IntSetting::new(
    "serverless.security.refresh_millis",
    10_000,
    1000,
    3_600_000,
    Scope::Node,
    "How long a snapshot of the security configuration is used, in milliseconds. Applies to the next refresh.",
)
.dynamic();

/// Each variable these settings replace and its setting.
pub fn moved() -> Vec<(&'static str, &'static Setting)> {
    // ALLOC: one entry a knob, at start.
    vec![
        ("OSS_SECURITY_JWT_PUBLIC_KEY", JWT_PUBLIC_KEY.setting()),
        ("OSS_SECURITY_JWT_HEADER", JWT_HEADER.setting()),
        (
            "OSS_SECURITY_JWT_URL_PARAMETER",
            JWT_URL_PARAMETER.setting(),
        ),
        ("OSS_SECURITY_JWT_SUBJECT_KEY", JWT_SUBJECT_KEY.setting()),
        ("OSS_SECURITY_JWT_ROLES_KEY", JWT_ROLES_KEY.setting()),
        ("OSS_SECURITY_JWT_ISSUER", JWT_ISSUER.setting()),
        ("OSS_SECURITY_JWT_AUDIENCE", JWT_AUDIENCE.setting()),
        (
            "OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS",
            JWT_MAX_LIFETIME.setting(),
        ),
        ("OSS_SECURITY_JWT_REQUIRE_EXP", JWT_REQUIRE_EXP.setting()),
        ("OSS_SECURITY_JWT_SKEW_SECONDS", JWT_SKEW.setting()),
        ("OSS_SECURITY_OIDC_URL", OIDC_URL.setting()),
        ("OSS_SECURITY_OIDC_JWKS_URI", OIDC_JWKS_URI.setting()),
        ("OSS_SECURITY_OIDC_AUDIENCE", OIDC_AUDIENCE.setting()),
        (
            "OSS_SECURITY_OIDC_AUDIENCE_ANY",
            OIDC_AUDIENCE_ANY.setting(),
        ),
        ("OSS_SECURITY_OIDC_SUBJECT_KEY", OIDC_SUBJECT_KEY.setting()),
        ("OSS_SECURITY_OIDC_ROLES_KEY", OIDC_ROLES_KEY.setting()),
        ("OSS_SECURITY_OIDC_SKEW_SECONDS", OIDC_SKEW.setting()),
        ("OSS_SECURITY_OIDC_REFRESH_SECONDS", OIDC_REFRESH.setting()),
        ("OSS_SECURITY_LDAP_URL", LDAP_URL.setting()),
        ("OSS_SECURITY_LDAP_STARTTLS", LDAP_STARTTLS.setting()),
        (
            "OSS_SECURITY_LDAP_NESTED_DEPTH",
            LDAP_NESTED_DEPTH.setting(),
        ),
        ("OSS_SECURITY_LDAP_USER_BASE", LDAP_USER_BASE.setting()),
        ("OSS_SECURITY_LDAP_BIND_DN", LDAP_BIND_DN.setting()),
        ("OSS_SECURITY_LDAP_USER_SEARCH", LDAP_USER_SEARCH.setting()),
        (
            "OSS_SECURITY_LDAP_USERNAME_ATTRIBUTE",
            LDAP_USERNAME_ATTRIBUTE.setting(),
        ),
        ("OSS_SECURITY_LDAP_ROLE_BASE", LDAP_ROLE_BASE.setting()),
        ("OSS_SECURITY_LDAP_ROLE_SEARCH", LDAP_ROLE_SEARCH.setting()),
        ("OSS_SECURITY_LDAP_ROLE_NAME", LDAP_ROLE_NAME.setting()),
        (
            "OSS_SECURITY_LDAP_USER_ROLE_ATTRIBUTE",
            LDAP_USER_ROLE_ATTRIBUTE.setting(),
        ),
        (
            "OSS_SECURITY_LDAP_AUTHZ_DOMAINS",
            LDAP_AUTHZ_DOMAINS.setting(),
        ),
        (
            "OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS",
            LDAP_AUTHZ_TTL.setting(),
        ),
        (
            "OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS",
            LDAP_AUTHZ_SKIP_USERS.setting(),
        ),
        (
            "OSS_SECURITY_PROXY_USER_HEADER",
            PROXY_USER_HEADER.setting(),
        ),
        (
            "OSS_SECURITY_PROXY_ROLES_HEADER",
            PROXY_ROLES_HEADER.setting(),
        ),
        (
            "OSS_SECURITY_PROXY_ROLES_SEPARATOR",
            PROXY_ROLES_SEPARATOR.setting(),
        ),
        (
            "OSS_SECURITY_PROXY_ATTR_PREFIX",
            PROXY_ATTR_PREFIX.setting(),
        ),
        ("OSS_SECURITY_PROXY_SUBJECTS", PROXY_SUBJECTS.setting()),
        ("OSS_SECURITY_ANONYMOUS_AUTH", ANONYMOUS_AUTH.setting()),
        (
            "OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE",
            CLIENTCERT_USERNAME_ATTRIBUTE.setting(),
        ),
        ("OSS_SECURITY_AUDIT_CATEGORIES", AUDIT_CATEGORIES.setting()),
        ("OSS_SECURITY_AUDIT_QUEUE", AUDIT_QUEUE.setting()),
        ("OSS_SECURITY_REFRESH_MS", REFRESH_MILLIS.setting()),
    ]
}

/// `message` with each moved variable named as the setting that replaced it, longest
/// variable first so `..._AUDIENCE_ANY` is not read as `..._AUDIENCE`.
#[must_use]
pub fn name_settings(message: &str) -> String {
    let mut all = moved();
    all.sort_by_key(|(var, _)| std::cmp::Reverse(var.len()));
    // ALLOC: one message, only on a refusal at start.
    let mut out = message.to_owned();
    for (var, setting) in all {
        out = out.replace(var, &format!("[{}]", setting.key));
    }
    out
}

/// A refusal of the settings `merged` would leave, run when an update is written: the readers
/// that a node runs at start, over the register's values and the node's own environment for
/// what stays there. A value that passes each key's own check but breaks a rule between keys
/// (an LDAP URL without a user base, an unknown audit category) would stop every node at its
/// next start, so it is refused here instead.
///
/// # Errors
///
/// The reader's message, naming the settings.
#[cfg(all(feature = "reader", feature = "writer"))]
pub fn check_merged(merged: &dyn oss_types::settings::Source) -> Result<(), String> {
    let env = |name: &str| std::env::var(name).ok();
    let get = crate::boot::persisted::over(env, merged);
    let named = |e: String| name_settings(&e);
    super::read(&get).map_err(named)?;
    super::read_audit(&get).map_err(named)?;
    super::read_front(&get).map_err(named)?;
    if let Some(ldap) = super::read_ldap(&get).map_err(named)? {
        crate::security_ldap::Ldap::new(ldap).map_err(named)?;
    }
    Ok(())
}

/// A message when a node whose JWT key is in the environment still sets, in the environment, a
/// rule that moved to a setting: those rules would be dropped and the key would then accept
/// more than it did.
#[must_use]
pub fn stale_jwt_rules(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    env("OSS_SECURITY_JWT_KEY")?;
    let stale: Vec<_> = [
        "OSS_SECURITY_JWT_ISSUER",
        "OSS_SECURITY_JWT_AUDIENCE",
        "OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS",
        "OSS_SECURITY_JWT_REQUIRE_EXP",
        "OSS_SECURITY_JWT_HEADER",
        "OSS_SECURITY_JWT_URL_PARAMETER",
    ]
    .into_iter()
    .filter(|var| env(var).is_some())
    .collect();
    (!stale.is_empty()).then(|| {
        name_settings(&format!(
            "{} are settings now and the environment's value is ignored; set them before \
             starting, or the key would accept tokens it used to refuse",
            stale.join(", ")
        ))
    })
}

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    JWT_PUBLIC_KEY.setting(),
    JWT_HEADER.setting(),
    JWT_URL_PARAMETER.setting(),
    JWT_SUBJECT_KEY.setting(),
    JWT_ROLES_KEY.setting(),
    JWT_ISSUER.setting(),
    JWT_AUDIENCE.setting(),
    JWT_MAX_LIFETIME.setting(),
    JWT_REQUIRE_EXP.setting(),
    JWT_SKEW.setting(),
    OIDC_URL.setting(),
    OIDC_JWKS_URI.setting(),
    OIDC_AUDIENCE.setting(),
    OIDC_AUDIENCE_ANY.setting(),
    OIDC_SUBJECT_KEY.setting(),
    OIDC_ROLES_KEY.setting(),
    OIDC_SKEW.setting(),
    OIDC_REFRESH.setting(),
    LDAP_URL.setting(),
    LDAP_STARTTLS.setting(),
    LDAP_NESTED_DEPTH.setting(),
    LDAP_USER_BASE.setting(),
    LDAP_BIND_DN.setting(),
    LDAP_USER_SEARCH.setting(),
    LDAP_USERNAME_ATTRIBUTE.setting(),
    LDAP_ROLE_BASE.setting(),
    LDAP_ROLE_SEARCH.setting(),
    LDAP_ROLE_NAME.setting(),
    LDAP_USER_ROLE_ATTRIBUTE.setting(),
    LDAP_AUTHZ_DOMAINS.setting(),
    LDAP_AUTHZ_TTL.setting(),
    LDAP_AUTHZ_SKIP_USERS.setting(),
    PROXY_USER_HEADER.setting(),
    PROXY_ROLES_HEADER.setting(),
    PROXY_ROLES_SEPARATOR.setting(),
    PROXY_ATTR_PREFIX.setting(),
    PROXY_SUBJECTS.setting(),
    ANONYMOUS_AUTH.setting(),
    CLIENTCERT_USERNAME_ATTRIBUTE.setting(),
    AUDIT_CATEGORIES.setting(),
    AUDIT_QUEUE.setting(),
    REFRESH_MILLIS.setting(),
];
