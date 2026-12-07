//! The trusted-proxy and anonymous domains' settings: the variables that configure them
//! ([ADR 0140](../../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)).

/// The shortest proxy secret accepted, in bytes.
pub const MIN_SECRET_BYTES: usize = 32;

/// The SHA-256 digest of the proxy secret; the secret itself is not kept.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretDigest(pub [u8; 32]);

impl std::fmt::Debug for SecretDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretDigest(..)")
    }
}

/// How a trusted proxy proves itself and which headers it sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySettings {
    /// `OSS_SECURITY_PROXY_SUBJECTS`: verified certificate names that are proxies.
    pub subjects: Vec<Box<str>>,
    /// Whether `subjects` are whole subject DNs (`OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE=DN`,
    /// [ADR 0144](../../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)):
    /// they then match only a DN the edge vouched for, never an attribute value.
    pub subjects_dn: bool,
    /// `OSS_SECURITY_PROXY_SECRET`, as its digest.
    pub secret: Option<SecretDigest>,
    /// `OSS_SECURITY_PROXY_USER_HEADER`, default `x-proxy-user`.
    pub user_header: String,
    /// `OSS_SECURITY_PROXY_ROLES_HEADER`, default `x-proxy-roles`.
    pub roles_header: String,
    /// `OSS_SECURITY_PROXY_ROLES_SEPARATOR`, a literal string, default `,`.
    pub separator: String,
    /// `OSS_SECURITY_PROXY_ATTR_PREFIX`: set, the domain is `extended-proxy`.
    pub attr_prefix: Option<String>,
}

/// The domains in front of the stored users: a trusted proxy and anonymous login.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontSettings {
    /// The proxy domain, when a subject or a secret is set.
    pub proxy: Option<ProxySettings>,
    /// `OSS_SECURITY_ANONYMOUS_AUTH`: anonymous login, off by default as on stock.
    pub anonymous: bool,
    /// `OSS_SECURITY_JWT_HEADER` (stock's `jwt_header`): the header a token is read from,
    /// lowercased; `None` for `Authorization`.
    pub jwt_header: Option<String>,
    /// `OSS_SECURITY_JWT_URL_PARAMETER` (stock's `jwt_url_parameter`): the query parameter a
    /// token is read from when no header carries one; off when unset.
    pub jwt_url_parameter: Option<String>,
}

/// Headers the node reads for framing, credentials, tenancy or the client address, which a
/// proxy header setting must never name: the server takes the proxy headers out of every
/// request, so naming one of these would drop it.
const NEEDED_HEADERS: [&str; 14] = [
    "authorization",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "expect",
    "host",
    "securitytenant",
    "te",
    "transfer-encoding",
    "upgrade",
    "x-forwarded-for",
    "x-oss-proxy-secret",
    "x-opaque-id",
];

/// Whether `name` is an HTTP header name (a token).
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// The proxy and anonymous domains from the variables `get` names.
///
/// # Errors
///
/// A message naming the variable that is unusable.
pub fn read_front(get: &impl Fn(&str) -> Option<String>) -> Result<FrontSettings, String> {
    let set = |key: &str| get(key).filter(|v| !v.is_empty());
    let anonymous = match set("OSS_SECURITY_ANONYMOUS_AUTH").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(other) => {
            return Err(format!(
                "OSS_SECURITY_ANONYMOUS_AUTH is [{other}], not true or false"
            ));
        }
    };
    let subjects_dn =
        get("OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE").as_deref() == Some(super::dn::DN_MODE);
    let subjects: Vec<Box<str>> = set("OSS_SECURITY_PROXY_SUBJECTS")
        .map(|v| {
            if subjects_dn {
                super::dn::split_list(&v)
                    .into_iter()
                    .map(Box::from)
                    .collect()
            } else {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(Box::from)
                    .collect()
            }
        })
        .unwrap_or_default();
    // A list written for the other mode would match nothing: refuse it at start.
    for s in &subjects {
        if subjects_dn && !super::dn::is_printed(s) {
            return Err(format!(
                "OSS_SECURITY_PROXY_SUBJECTS entry [{s}] is not a DN as the edge prints it (RFC 2253, `;` between entries, no space after `,`)"
            ));
        }
        if !subjects_dn && s.contains('=') {
            return Err(format!(
                "OSS_SECURITY_PROXY_SUBJECTS entry [{s}] is a DN; set OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE=DN to list DNs"
            ));
        }
    }
    let secret = match get("OSS_SECURITY_PROXY_SECRET") {
        None => None,
        Some(s) if s.len() < MIN_SECRET_BYTES => {
            return Err(format!(
                "OSS_SECURITY_PROXY_SECRET is at least {MIN_SECRET_BYTES} bytes"
            ));
        }
        Some(s) => {
            let digest = ring::digest::digest(&ring::digest::SHA256, s.as_bytes());
            let mut bytes = [0u8; 32];
            bytes.copy_from_slice(digest.as_ref());
            Some(SecretDigest(bytes))
        }
    };
    let (jwt_header, jwt_url_parameter) = read_token_sources(&set)?;
    if subjects.is_empty() && secret.is_none() {
        return Ok(FrontSettings {
            proxy: None,
            anonymous,
            jwt_header,
            jwt_url_parameter,
        });
    }
    let header = |key: &str, default: &str| {
        let name = set(key).unwrap_or_else(|| default.to_owned());
        if is_header_name(&name) {
            Ok(name.to_ascii_lowercase())
        } else {
            Err(format!("{key} is [{name}], not a header name"))
        }
    };
    let header = |key: &str, default: &str| {
        let name = header(key, default)?;
        if NEEDED_HEADERS.contains(&name.as_str()) {
            return Err(format!("{key} is [{name}], a header the node needs"));
        }
        Ok(name)
    };
    let user_header = header("OSS_SECURITY_PROXY_USER_HEADER", "x-proxy-user")?;
    let roles_header = header("OSS_SECURITY_PROXY_ROLES_HEADER", "x-proxy-roles")?;
    if user_header == roles_header {
        return Err(
            "OSS_SECURITY_PROXY_USER_HEADER and OSS_SECURITY_PROXY_ROLES_HEADER are the same"
                .to_owned(),
        );
    }
    let separator = get("OSS_SECURITY_PROXY_ROLES_SEPARATOR").unwrap_or_else(|| ",".to_owned());
    // Stock reads the separator as a regex; a literal one with no metacharacter reads the same.
    if separator.is_empty() || separator.contains(|c| ".^$*+?()[]{}|\\".contains(c)) {
        return Err(format!(
            "OSS_SECURITY_PROXY_ROLES_SEPARATOR is [{separator}]; it is a literal string, \
             not empty and without a regex metacharacter"
        ));
    }
    let attr_prefix = set("OSS_SECURITY_PROXY_ATTR_PREFIX")
        .map(|p| {
            if is_header_name(&p) {
                Ok(p.to_ascii_lowercase())
            } else {
                Err(format!(
                    "OSS_SECURITY_PROXY_ATTR_PREFIX is [{p}], not a header name prefix"
                ))
            }
        })
        .transpose()?;
    if let Some(prefix) = &attr_prefix {
        let shadows = NEEDED_HEADERS
            .iter()
            .copied()
            .chain([user_header.as_str(), roles_header.as_str()])
            .find(|h| h.starts_with(prefix.as_str()));
        if let Some(h) = shadows {
            return Err(format!(
                "OSS_SECURITY_PROXY_ATTR_PREFIX is [{prefix}], which would take [{h}] as an attribute"
            ));
        }
    }
    Ok(FrontSettings {
        proxy: Some(ProxySettings {
            subjects,
            subjects_dn,
            secret,
            user_header,
            roles_header,
            separator,
            attr_prefix,
        }),
        anonymous,
        jwt_header,
        jwt_url_parameter,
    })
}

/// The JWT header and URL parameter: a header name that is no header the node needs, and a
/// parameter name of letters, digits, `_`, `-` and `.`.
fn read_token_sources(
    set: &impl Fn(&str) -> Option<String>,
) -> Result<(Option<String>, Option<String>), String> {
    let header = match set("OSS_SECURITY_JWT_HEADER").map(|h| h.to_ascii_lowercase()) {
        None => None,
        Some(h) if h == "authorization" => None,
        Some(h) if !is_header_name(&h) || NEEDED_HEADERS.contains(&h.as_str()) || h == "cookie" => {
            return Err(format!(
                "OSS_SECURITY_JWT_HEADER is [{h}], not a header name the node leaves free"
            ));
        }
        Some(h) => Some(h),
    };
    let parameter = set("OSS_SECURITY_JWT_URL_PARAMETER");
    if let Some(p) = &parameter
        && !p
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        return Err(format!(
            "OSS_SECURITY_JWT_URL_PARAMETER is [{p}], not letters, digits, _, - and ."
        ));
    }
    Ok((header, parameter))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pairs: &[(&str, &str)]) -> Result<FrontSettings, String> {
        read_front(&|key: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn nothing_set_is_no_proxy_and_no_anonymous() {
        assert_eq!(read(&[]), Ok(FrontSettings::default()));
        let on = read(&[("OSS_SECURITY_ANONYMOUS_AUTH", "true")]).expect("reads");
        assert!(on.anonymous && on.proxy.is_none());
        assert!(read(&[("OSS_SECURITY_ANONYMOUS_AUTH", "yes")]).is_err());
    }

    #[test]
    fn the_jwt_header_and_url_parameter_are_names_the_node_leaves_free() {
        let front = read(&[
            ("OSS_SECURITY_JWT_HEADER", "X-Auth-Token"),
            ("OSS_SECURITY_JWT_URL_PARAMETER", "access_token"),
        ])
        .expect("reads");
        assert_eq!(front.jwt_header.as_deref(), Some("x-auth-token"));
        assert_eq!(front.jwt_url_parameter.as_deref(), Some("access_token"));
        let header = |h: &'static str| read(&[("OSS_SECURITY_JWT_HEADER", h)]);
        assert_eq!(header("Authorization").map(|f| f.jwt_header), Ok(None));
        for refused in [
            "host",
            "content-length",
            "cookie",
            "securitytenant",
            "x-oss-proxy-secret",
            "a b",
        ] {
            assert!(header(refused).is_err(), "{refused}");
        }
        assert!(read(&[("OSS_SECURITY_JWT_URL_PARAMETER", "a&b")]).is_err());
    }

    // docs/specs/security-parity AC-38
    #[test]
    fn in_dn_mode_the_list_holds_printed_dns_split_on_semicolons() {
        let dn = |list: &'static str| {
            read(&[
                ("OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE", "DN"),
                ("OSS_SECURITY_PROXY_SUBJECTS", list),
            ])
        };
        let proxy = dn("CN=nginx,O=Acme; CN=lb\\;x,O=Acme")
            .expect("reads")
            .proxy
            .expect("proxy");
        assert!(proxy.subjects_dn);
        assert_eq!(
            proxy.subjects,
            [Box::from("CN=nginx,O=Acme"), Box::from("CN=lb\\;x,O=Acme")]
        );
        for refused in ["nginx,lb", "CN=nginx, O=Acme", "cn=nginx"] {
            assert!(dn(refused).is_err(), "{refused}");
        }
        let cn = read(&[("OSS_SECURITY_PROXY_SUBJECTS", "CN=nginx")]);
        assert!(cn.is_err(), "a DN listed in attribute mode");
        let plain = read(&[("OSS_SECURITY_PROXY_SUBJECTS", "nginx")]).expect("reads");
        assert!(!plain.proxy.expect("proxy").subjects_dn);
    }

    #[test]
    fn a_subject_list_gives_stock_header_names() {
        let front = read(&[("OSS_SECURITY_PROXY_SUBJECTS", " nginx , ,lb ")]).expect("reads");
        let proxy = front.proxy.expect("proxy");
        assert_eq!(proxy.subjects, [Box::from("nginx"), Box::from("lb")]);
        assert_eq!(proxy.secret, None);
        assert_eq!(proxy.user_header, "x-proxy-user");
        assert_eq!(proxy.roles_header, "x-proxy-roles");
        assert_eq!(proxy.separator, ",");
        assert_eq!(proxy.attr_prefix, None);
    }

    #[test]
    fn a_secret_is_kept_as_its_digest_and_must_be_long() {
        let proxy = read(&[
            ("OSS_SECURITY_PROXY_SECRET", SECRET),
            ("OSS_SECURITY_PROXY_USER_HEADER", "X-User"),
            ("OSS_SECURITY_PROXY_ATTR_PREFIX", "X-Attr-"),
            ("OSS_SECURITY_PROXY_ROLES_SEPARATOR", ";"),
        ])
        .expect("reads")
        .proxy
        .expect("proxy");
        let digest = ring::digest::digest(&ring::digest::SHA256, SECRET.as_bytes());
        assert_eq!(
            proxy.secret.as_ref().map(|d| &d.0[..]),
            Some(digest.as_ref())
        );
        assert_eq!(format!("{:?}", proxy.secret), "Some(SecretDigest(..))");
        assert_eq!(proxy.user_header, "x-user");
        assert_eq!(proxy.attr_prefix.as_deref(), Some("x-attr-"));
        assert_eq!(proxy.separator, ";");
        let short = read(&[("OSS_SECURITY_PROXY_SECRET", "short")]);
        assert!(short.is_err_and(|e| e.contains("at least 32")));
    }

    #[test]
    fn unusable_names_and_separators_are_refused() {
        let with = |key: &'static str, value: &'static str| {
            read(&[("OSS_SECURITY_PROXY_SUBJECTS", "nginx"), (key, value)])
        };
        assert!(with("OSS_SECURITY_PROXY_USER_HEADER", "x user").is_err());
        assert!(with("OSS_SECURITY_PROXY_ROLES_HEADER", "x-proxy-user").is_err());
        assert!(with("OSS_SECURITY_PROXY_ROLES_SEPARATOR", "|").is_err());
        assert!(with("OSS_SECURITY_PROXY_ROLES_SEPARATOR", "").is_err());
        assert!(with("OSS_SECURITY_PROXY_ATTR_PREFIX", "x:attr").is_err());
        assert!(with("OSS_SECURITY_PROXY_ROLES_SEPARATOR", " ; ").is_ok());
        for needed in [
            "Authorization",
            "content-length",
            "securitytenant",
            "x-forwarded-for",
        ] {
            assert!(
                with("OSS_SECURITY_PROXY_USER_HEADER", needed).is_err(),
                "{needed}"
            );
            assert!(
                with("OSS_SECURITY_PROXY_ROLES_HEADER", needed).is_err(),
                "{needed}"
            );
        }
        // A prefix may not take a needed header, or the user or roles header, as an attribute.
        assert!(with("OSS_SECURITY_PROXY_ATTR_PREFIX", "a").is_err());
        assert!(with("OSS_SECURITY_PROXY_ATTR_PREFIX", "x-proxy-").is_err());
        assert!(with("OSS_SECURITY_PROXY_ATTR_PREFIX", "x-proxy-ext-").is_ok());
    }
}
