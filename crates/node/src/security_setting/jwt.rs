//! The JSON Web Token domain's settings: the variables that configure it.

use super::admin_pair;

/// Where a domain's signing keys come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keys {
    /// The one configured key.
    Fixed(crate::security_jwt::Key),
    /// Several configured keys (rotation), tried in order.
    Several(Vec<crate::security_jwt::Key>),
    /// The keys an OpenID Connect provider publishes.
    Discovered(crate::security_oidc::Discovery),
}

/// The domain a JSON Web Token is checked by: its keys and its rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtSettings {
    /// The signing keys.
    pub keys: Keys,
    /// What a token must say.
    pub rules: oss_coordinator::security::Rules,
}

/// The static administrator and the JSON Web Token domain.
pub type Settings = (Option<(String, String)>, Option<JwtSettings>);

/// The administrator and the JWT domain, from the variables `get` names.
///
/// # Errors
///
/// A message naming the variable that is unusable.
pub fn read(get: &impl Fn(&str) -> Option<String>) -> Result<Settings, String> {
    let set = |key: &str| get(key).filter(|v| !v.is_empty());
    let admin = admin_pair(
        set("OSS_SECURITY_ADMIN_USER"),
        set("OSS_SECURITY_ADMIN_HASH"),
    )?;
    let number = |key: &str, default: u64| match set(key) {
        None => Ok(default),
        Some(v) => v
            .parse::<u64>()
            .map_err(|_| format!("{key} is a whole number of seconds")),
    };
    if let Some(url) = set("OSS_SECURITY_OIDC_URL") {
        if set("OSS_SECURITY_JWT_KEY").is_some() || set("OSS_SECURITY_JWT_PUBLIC_KEY").is_some() {
            return Err("OSS_SECURITY_OIDC_URL and OSS_SECURITY_JWT_KEY are exclusive".to_owned());
        }
        if set("OSS_SECURITY_JWT_REQUIRE_EXP").is_some() {
            return Err(
                "OSS_SECURITY_JWT_REQUIRE_EXP applies to a configured key, not OSS_SECURITY_OIDC_URL"
                    .to_owned(),
            );
        }
        if !crate::security_fetch::allowed(&url) {
            return Err(
                "OSS_SECURITY_OIDC_URL is an https address, or http to a loopback host".to_owned(),
            );
        }
        // A provider's issuer is shared by every app it serves, so a token
        // for another app must not pass: an audience is required, or the
        // operator says in so many words that any is fine.
        let audience = set("OSS_SECURITY_OIDC_AUDIENCE");
        let any = set("OSS_SECURITY_OIDC_AUDIENCE_ANY").is_some_and(|v| v == "true");
        if audience.is_none() && !any {
            return Err(
                "OSS_SECURITY_OIDC_AUDIENCE (the client id) is required; set \
                 OSS_SECURITY_OIDC_AUDIENCE_ANY=true to accept any audience"
                    .to_owned(),
            );
        }
        let jwks_uri = set("OSS_SECURITY_OIDC_JWKS_URI");
        if jwks_uri
            .as_deref()
            .is_some_and(|u| !crate::security_fetch::allowed(u))
        {
            return Err(
                "OSS_SECURITY_OIDC_JWKS_URI is an https address, or http to a loopback host"
                    .to_owned(),
            );
        }
        let rules = oss_coordinator::security::Rules {
            subject_key: set("OSS_SECURITY_OIDC_SUBJECT_KEY").unwrap_or_else(|| "sub".to_owned()),
            roles_key: set("OSS_SECURITY_OIDC_ROLES_KEY"),
            issuer: None,
            audience,
            skew: number("OSS_SECURITY_OIDC_SKEW_SECONDS", 30)?.min(3600),
            max_lifetime: None,
            require_exp: true,
        };
        let discovery = crate::security_oidc::Discovery {
            url,
            jwks_uri,
            refresh_secs: number("OSS_SECURITY_OIDC_REFRESH_SECONDS", 600)?.max(30),
        };
        let keys = Keys::Discovered(discovery);
        return Ok((admin, Some(JwtSettings { keys, rules })));
    }
    // ALLOC: at most MAX_KEYS keys, once, at start.
    let mut keys = Vec::new();
    if let Some(secrets) = set("OSS_SECURITY_JWT_KEY") {
        for secret in secrets.split(',').filter(|s| !s.trim().is_empty()) {
            keys.push(crate::security_jwt::Key::secret(secret)?);
        }
        if keys.is_empty() {
            return Err("OSS_SECURITY_JWT_KEY is set but holds no secret".to_owned());
        }
    }
    if let Some(pem) = set("OSS_SECURITY_JWT_PUBLIC_KEY") {
        keys.extend(crate::security_jwt::Key::public_all(&pem)?);
    }
    if keys.len() > crate::security_jwt::MAX_KEYS {
        return Err(format!(
            "OSS_SECURITY_JWT_KEY and OSS_SECURITY_JWT_PUBLIC_KEY hold at most {} keys",
            crate::security_jwt::MAX_KEYS
        ));
    }
    let require_exp = match set("OSS_SECURITY_JWT_REQUIRE_EXP").as_deref() {
        None | Some("true") => true,
        Some("false") => false,
        Some(other) => {
            return Err(format!(
                "OSS_SECURITY_JWT_REQUIRE_EXP is [{other}], not true or false"
            ));
        }
    };
    if keys.is_empty() {
        return Ok((admin, None));
    }
    if !require_exp && set("OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS").is_some() {
        return Err(
            "OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS needs OSS_SECURITY_JWT_REQUIRE_EXP".to_owned(),
        );
    }
    if !require_exp && set("OSS_SECURITY_JWT_URL_PARAMETER").is_some() {
        return Err(
            "OSS_SECURITY_JWT_URL_PARAMETER needs OSS_SECURITY_JWT_REQUIRE_EXP: a token in a \
             URL leaks, and one without exp never expires"
                .to_owned(),
        );
    }
    let rules = oss_coordinator::security::Rules {
        subject_key: set("OSS_SECURITY_JWT_SUBJECT_KEY").unwrap_or_else(|| "sub".to_owned()),
        roles_key: set("OSS_SECURITY_JWT_ROLES_KEY"),
        issuer: set("OSS_SECURITY_JWT_ISSUER"),
        audience: set("OSS_SECURITY_JWT_AUDIENCE"),
        skew: number("OSS_SECURITY_JWT_SKEW_SECONDS", 30)?.min(3600),
        max_lifetime: set("OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS")
            .map(|_| number("OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS", 0))
            .transpose()?,
        require_exp,
    };
    let keys = if keys.len() == 1 {
        Keys::Fixed(keys.remove(0))
    } else {
        Keys::Several(keys)
    };
    Ok((admin, Some(JwtSettings { keys, rules })))
}
