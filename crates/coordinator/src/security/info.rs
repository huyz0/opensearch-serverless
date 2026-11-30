//! The answers of the security plugin's configuration and information
//! routes: `securityconfig`, `permissionsinfo`, the routes stock keeps
//! closed, and the cache flush.
//!
//! Shapes are the recorded 3.10.0 answers
//! (`fixtures/compat/security-api/security-api.json`).

use oss_doc::mapping::json::write_str;

use super::{Answer, Config, Rules, Who};

/// The configuration this node enforces, in the plugin's shape: HTTP basic
/// against the internal users is the one authentication domain, nothing
/// authorizes beyond the roles, and Dashboards tenancy is off. Slices that
/// add an authentication backend extend this answer with it.
const SECURITY_CONFIG: &str = r#"{"config":{"dynamic":{"api_tokens":{"enabled":false,"max_duration_seconds":7776000,"max_tokens":100},"auth_failure_listeners":{},"authc":{"basic_internal_auth_domain":{"authentication_backend":{"config":{},"type":"intern"},"description":"Authenticate via HTTP Basic against internal users database","http_authenticator":{"challenge":true,"config":{},"type":"basic"},"http_enabled":true,"order":4}},"authz":{},"disable_intertransport_auth":false,"disable_rest_auth":false,"do_not_fail_on_forbidden":false,"do_not_fail_on_forbidden_empty":false,"filtered_alias_mode":"warn","hosts_resolver_mode":"ip-only","http":{"anonymous_auth_enabled":false,"xff":{"enabled":false,"internalProxies":"192\\.168\\.0\\.10|192\\.168\\.0\\.11","remoteIpHeader":"X-Forwarded-For"}},"kibana":{"default_tenant":"","index":".kibana","multitenancy_enabled":false,"preferred_tenants":[],"private_tenant_enabled":false,"server_username":"kibanaserver"},"multi_rolespan_enabled":true,"on_behalf_of":{"enabled":false},"privileges_evaluation_ignore_unauthorized_indices":true,"respect_request_indices_options":false}}}"#;

/// `GET /_plugins/_security/api/securityconfig`. With a JSON Web Token
/// domain configured it lists `jwt_auth_domain` beside the basic one, its
/// signing key redacted.
pub fn securityconfig(jwt: Option<&Rules>) -> String {
    let Some(rules) = jwt else {
        // ALLOC: one answer a request.
        return SECURITY_CONFIG.to_owned();
    };
    let (roles, subject) = keys_of(rules);
    // ALLOC: one answer a request.
    let domain = format!(
        r#","jwt_auth_domain":{{"authentication_backend":{{"config":{{}},"type":"noop"}},"description":"Authenticate via a JSON Web Token","http_authenticator":{{"challenge":false,"config":{{"jwt_header":"Authorization","roles_key":{roles},"signing_key":"******","subject_key":{subject}}},"type":"jwt"}},"http_enabled":true,"order":1}}"#
    );
    with_domain(&domain)
}

/// `securityconfig` with an OpenID Connect domain: `openid_auth_domain`
/// naming the discovery URL `url` beside the basic one.
pub fn securityconfig_openid(rules: &Rules, url: &str) -> String {
    let (roles, subject) = keys_of(rules);
    // ALLOC: one answer a request.
    let mut link = String::new();
    write_str(&mut link, url);
    // ALLOC: one answer a request.
    let domain = format!(
        r#","openid_auth_domain":{{"authentication_backend":{{"config":{{}},"type":"noop"}},"description":"Authenticate via an OpenID Connect provider","http_authenticator":{{"challenge":false,"config":{{"openid_connect_url":{link},"roles_key":{roles},"subject_key":{subject}}},"type":"openid"}},"http_enabled":true,"order":1}}"#
    );
    with_domain(&domain)
}

/// The JSON text of a domain's roles key (`null` when none) and subject key.
fn keys_of(rules: &Rules) -> (String, String) {
    // ALLOC: one answer a request.
    let mut roles = String::from("null");
    if let Some(key) = &rules.roles_key {
        roles.clear();
        write_str(&mut roles, key);
    }
    // ALLOC: one answer a request.
    let mut subject = String::new();
    write_str(&mut subject, &rules.subject_key);
    (roles, subject)
}

/// The configuration with `domain` added after the basic domain.
fn with_domain(domain: &str) -> String {
    // ALLOC: one answer a request.
    let mut config = String::new();
    // The basic domain is the last of `authc`: its closing brace ends it.
    let marker = r#""order":4}"#;
    match SECURITY_CONFIG.split_once(marker) {
        Some((before, after)) => {
            config.push_str(before);
            config.push_str(marker);
            config.push_str(domain);
            config.push_str(after);
        }
        None => config.push_str(SECURITY_CONFIG),
    }
    config
}

/// The parts of an LDAP domain `securityconfig` shows. The bind password is
/// never among them.
pub struct LdapView<'a> {
    /// `host:port`.
    pub host: &'a str,
    /// Whether the connection is TLS.
    pub tls: bool,
    /// The service account's DN, if one is used.
    pub bind_dn: Option<&'a str>,
    /// Where users are searched.
    pub user_base: &'a str,
    /// The user filter.
    pub user_search: &'a str,
    /// The attribute that names the user.
    pub username_attribute: &'a str,
}

/// `config` (an answer of [`securityconfig`] or [`securityconfig_openid`])
/// with an `ldap` domain added after the basic one, its password redacted.
pub fn securityconfig_ldap(config: &str, ldap: &LdapView<'_>) -> String {
    // ALLOC: one answer a request.
    let (mut host, mut dn, mut base, mut search, mut attr) = Default::default();
    write_str(&mut host, ldap.host);
    write_str(&mut dn, ldap.bind_dn.unwrap_or_default());
    write_str(&mut base, ldap.user_base);
    write_str(&mut search, ldap.user_search);
    write_str(&mut attr, ldap.username_attribute);
    let ssl = ldap.tls;
    // ALLOC: one answer a request.
    let domain = format!(
        r#","ldap":{{"authentication_backend":{{"config":{{"bind_dn":{dn},"enable_ssl":{ssl},"hosts":[{host}],"password":"******","userbase":{base},"username_attribute":{attr},"usersearch":{search}}},"type":"ldap"}},"description":"Authenticate via LDAP or Active Directory","http_authenticator":{{"challenge":false,"config":{{}},"type":"basic"}},"http_enabled":true,"order":5}}"#
    );
    let marker = r#""order":4}"#;
    // ALLOC: one answer a request.
    match config.split_once(marker) {
        // ALLOC: one answer a request.
        Some((before, after)) => format!("{before}{marker}{domain}{after}"),
        // ALLOC: one answer a request.
        None => config.to_owned(),
    }
}

/// What stock answers for the routes it keeps closed unless its
/// `restapi.allow_securityconfig_modification` is set: changing
/// `securityconfig`, the allow list, and the TLS certificates.
pub fn access_denied() -> Answer {
    Answer {
        status: 403,
        // ALLOC: one answer a request.
        body: r#"{"status":"FORBIDDEN","message":"Access denied"}"#.to_owned(),
    }
}

/// `DELETE /_plugins/_security/api/cache`.
pub fn cache_flushed() -> Answer {
    Answer {
        status: 200,
        // ALLOC: one answer a request.
        body: r#"{"status":"OK","message":"Cache flushed successfully."}"#.to_owned(),
    }
}

/// `GET /_plugins/_security/api/permissionsinfo` for an administrator.
pub fn permissionsinfo<'a>(config: &'a Config, who: impl Into<Who<'a>>) -> String {
    let who = who.into();
    let name = who.name;
    let backend = config.backend_roles_of(who).join(", ");
    // ALLOC: one answer a request.
    let mut who = String::new();
    // ALLOC: one answer a request.
    write_str(
        &mut who,
        &format!("User [name={name}, backend_roles=[{backend}], requestedTenant=null]"),
    );
    // ALLOC: one answer a request.
    let mut user = String::new();
    write_str(&mut user, name);
    // ALLOC: one answer a request.
    format!(
        r#"{{"user":{who},"user_name":{user},"has_api_access":true,"disabled_endpoints":{{}}}}"#
    )
}
