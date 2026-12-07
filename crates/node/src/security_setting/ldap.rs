//! The LDAP domain's settings: the variables that configure it.

use crate::security_ldap::{Address, LdapSettings};

/// The deepest `OSS_SECURITY_LDAP_NESTED_DEPTH`.
pub const MAX_NESTED_DEPTH: u8 = 8;

/// The most bytes of a CA file.
const MAX_CA_FILE: usize = 1 << 20;

/// `path` read in chunks, refused past [`MAX_CA_FILE`].
fn read_bounded(path: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = [0u8; 8192];
    // ALLOC: one PEM file, once at start, at most MAX_CA_FILE.
    let mut out = Vec::new();
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) > MAX_CA_FILE {
            return Err(std::io::Error::other("larger than 1 MiB"));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// The LDAP domain from the variables `get` names, if `OSS_SECURITY_LDAP_URL` is set.
///
/// # Errors
///
/// A message naming the variable that is unusable.
pub fn read_ldap(get: &impl Fn(&str) -> Option<String>) -> Result<Option<LdapSettings>, String> {
    let set = |key: &str| get(key).filter(|v| !v.is_empty());
    let Some(url) = set("OSS_SECURITY_LDAP_URL") else {
        return Ok(None);
    };
    let starttls = match set("OSS_SECURITY_LDAP_STARTTLS").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(other) => {
            return Err(format!(
                "OSS_SECURITY_LDAP_STARTTLS is [{other}], not true or false"
            ));
        }
    };
    let addresses = Address::parse_list(&url, starttls)?;
    let nested_depth = match set("OSS_SECURITY_LDAP_NESTED_DEPTH") {
        None => 0,
        Some(d) => d
            .parse::<u8>()
            .ok()
            .filter(|d| *d <= MAX_NESTED_DEPTH)
            .ok_or_else(|| {
                format!("OSS_SECURITY_LDAP_NESTED_DEPTH is [{d}], not 0 to {MAX_NESTED_DEPTH}")
            })?,
    };
    let Some(user_base) = set("OSS_SECURITY_LDAP_USER_BASE") else {
        return Err(
            "OSS_SECURITY_LDAP_USER_BASE is required with OSS_SECURITY_LDAP_URL".to_owned(),
        );
    };
    let bind_dn = set("OSS_SECURITY_LDAP_BIND_DN");
    let bind_password = set("OSS_SECURITY_LDAP_BIND_PASSWORD");
    // A bind with a DN and no password is an anonymous bind that says it succeeded.
    if bind_dn.is_some() != bind_password.is_some() {
        return Err(
            "OSS_SECURITY_LDAP_BIND_DN and OSS_SECURITY_LDAP_BIND_PASSWORD go together".to_owned(),
        );
    }
    let mut ca = Vec::new();
    if let Some(path) = set("OSS_SECURITY_LDAP_CA_FILE") {
        let pem =
            read_bounded(&path).map_err(|e| format!("OSS_SECURITY_LDAP_CA_FILE {path}: {e}"))?;
        for der in rustls::pki_types::pem::PemObject::pem_slice_iter(&pem) {
            ca.push(der.map_err(|_| format!("OSS_SECURITY_LDAP_CA_FILE {path} is not PEM"))?);
        }
        if ca.is_empty() {
            return Err(format!(
                "OSS_SECURITY_LDAP_CA_FILE {path} holds no certificate"
            ));
        }
    }
    let user_search =
        set("OSS_SECURITY_LDAP_USER_SEARCH").unwrap_or_else(|| "(uid={0})".to_owned());
    let role_search =
        set("OSS_SECURITY_LDAP_ROLE_SEARCH").unwrap_or_else(|| "(member={0})".to_owned());
    if !user_search.contains("{0}") || !role_search.contains("{0}") {
        return Err(
            "OSS_SECURITY_LDAP_USER_SEARCH and _ROLE_SEARCH name the value as {0}".to_owned(),
        );
    }
    let bind_dn_set = bind_dn.is_some();
    Ok(Some(LdapSettings {
        addresses,
        bind_dn,
        bind_password: bind_password.unwrap_or_default(),
        user_base,
        user_search,
        username_attribute: set("OSS_SECURITY_LDAP_USERNAME_ATTRIBUTE")
            .unwrap_or_else(|| "uid".to_owned()),
        role_base: set("OSS_SECURITY_LDAP_ROLE_BASE"),
        role_search,
        role_name: set("OSS_SECURITY_LDAP_ROLE_NAME").unwrap_or_else(|| "cn".to_owned()),
        user_role_attribute: set("OSS_SECURITY_LDAP_USER_ROLE_ATTRIBUTE"),
        nested_depth,
        authz: read_authz(&set, bind_dn_set)?,
        ca,
    }))
}

/// The most names in `OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS`.
pub const MAX_SKIP_USERS: usize = 64;

/// The role lookup for users of other domains, if `OSS_SECURITY_LDAP_AUTHZ_DOMAINS` names any
/// ([ADR 0143](../../../../docs/adr/0143-ldap-gives-roles-to-users-of-other-domains.md)).
fn read_authz(
    set: &impl Fn(&str) -> Option<String>,
    service_account: bool,
) -> Result<Option<crate::security_ldap_authz::AuthzSettings>, String> {
    use crate::security_ldap_authz::{AuthzSettings, Kind};
    let Some(domains) = set("OSS_SECURITY_LDAP_AUTHZ_DOMAINS") else {
        return Ok(None);
    };
    // ALLOC: at most four kinds, once, at start.
    let mut kinds = Vec::new();
    for name in domains.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let kind = Kind::parse(name).ok_or_else(|| {
            format!(
                "OSS_SECURITY_LDAP_AUTHZ_DOMAINS names [{name}], not jwt, openid, proxy or cert"
            )
        })?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if kinds.is_empty() {
        return Ok(None);
    }
    if !service_account {
        return Err("OSS_SECURITY_LDAP_AUTHZ_DOMAINS needs OSS_SECURITY_LDAP_BIND_DN".to_owned());
    }
    let ttl = match set("OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS") {
        None => 3600,
        Some(t) => t
            .parse::<u64>()
            .ok()
            .filter(|t| (60..=86_400).contains(t))
            .ok_or_else(|| {
                format!("OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS is [{t}], not 60 to 86400")
            })?,
    };
    // ALLOC: at most MAX_SKIP_USERS names, once, at start.
    let skip_users: Vec<String> = set("OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if skip_users.len() > MAX_SKIP_USERS {
        return Err(format!(
            "OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS lists at most {MAX_SKIP_USERS} names"
        ));
    }
    Ok(Some(AuthzSettings {
        kinds,
        ttl_millis: ttl.saturating_mul(1000),
        skip_users,
    }))
}

#[cfg(test)]
mod tests {
    use super::read_ldap;

    fn read(extra: &[(&str, &str)]) -> Result<bool, String> {
        let mut vars = vec![
            ("OSS_SECURITY_LDAP_URL", "ldaps://dir.example.org"),
            ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
        ];
        vars.extend_from_slice(extra);
        let get = |k: &str| {
            vars.iter()
                .rev()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        read_ldap(&get).map(|l| l.is_some_and(|l| !l.ca.is_empty()))
    }

    // docs/specs/security-complete AC-37
    #[test]
    fn a_ca_file_adds_the_operators_roots() {
        let dir = std::env::temp_dir().join(format!("oss-ldap-ca-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let key =
            rcgen::generate_simple_self_signed(vec!["dir.example.org".to_owned()]).expect("cert");
        let good = dir.join("ca.pem");
        std::fs::write(&good, key.cert.pem()).expect("write");
        let none = dir.join("none.pem");
        std::fs::write(&none, "no certificate here").expect("write");
        let junk = dir.join("junk.pem");
        std::fs::write(
            &junk,
            "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n",
        )
        .expect("write");
        assert_eq!(read(&[]), Ok(false));
        assert_eq!(
            read(&[("OSS_SECURITY_LDAP_CA_FILE", good.to_str().expect("utf8"))]),
            Ok(true)
        );
        for bad in [&none, &junk] {
            let got = read(&[("OSS_SECURITY_LDAP_CA_FILE", bad.to_str().expect("utf8"))]);
            assert!(got.is_err(), "{bad:?}: {got:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // docs/specs/security-parity AC-30, AC-31, AC-32, AC-33
    #[test]
    fn hosts_starttls_nesting_and_the_role_attribute_are_read() {
        let get = |pairs: &[(&str, &str)]| {
            read_ldap(&|k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            })
        };
        let base = [
            (
                "OSS_SECURITY_LDAP_URL",
                "ldap://a.example, ldap://b.example:1389",
            ),
            ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
            ("OSS_SECURITY_LDAP_STARTTLS", "true"),
            ("OSS_SECURITY_LDAP_NESTED_DEPTH", "3"),
            ("OSS_SECURITY_LDAP_USER_ROLE_ATTRIBUTE", "memberOf"),
        ];
        let l = get(&base).expect("valid").expect("on");
        assert_eq!(l.addresses.len(), 2);
        assert!(l.addresses.iter().all(|a| a.starttls && !a.tls));
        assert_eq!(
            (l.nested_depth, l.user_role_attribute.as_deref()),
            (3, Some("memberOf"))
        );
        let plain = [
            ("OSS_SECURITY_LDAP_URL", "ldaps://a.example"),
            ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
        ];
        let l = get(&plain).expect("valid").expect("on");
        assert_eq!((l.nested_depth, l.user_role_attribute), (0, None));
        for bad in [
            &[
                ("OSS_SECURITY_LDAP_URL", "ldap://a.example"),
                ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
            ][..],
            &[
                ("OSS_SECURITY_LDAP_URL", "ldaps://a.example"),
                ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
                ("OSS_SECURITY_LDAP_STARTTLS", "true"),
            ],
            &[
                ("OSS_SECURITY_LDAP_URL", "ldap://a.example"),
                ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
                ("OSS_SECURITY_LDAP_STARTTLS", "yes"),
            ],
            &[
                ("OSS_SECURITY_LDAP_URL", "ldaps://a.example"),
                ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
                ("OSS_SECURITY_LDAP_NESTED_DEPTH", "9"),
            ],
        ] {
            assert!(get(bad).is_err(), "{bad:?}");
        }
    }

    // docs/specs/security-parity AC-34
    #[test]
    fn role_lookups_for_other_domains_need_a_service_account_and_bounded_settings() {
        use crate::security_ldap_authz::Kind;
        let read = |extra: &[(&str, &str)]| {
            let mut vars = vec![
                ("OSS_SECURITY_LDAP_URL", "ldaps://a.example"),
                ("OSS_SECURITY_LDAP_USER_BASE", "dc=x"),
                ("OSS_SECURITY_LDAP_BIND_DN", "cn=svc"),
                ("OSS_SECURITY_LDAP_BIND_PASSWORD", "pw"),
            ];
            vars.extend_from_slice(extra);
            read_ldap(&|k: &str| {
                vars.iter()
                    .rev()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            })
        };
        assert_eq!(read(&[]).expect("valid").expect("on").authz, None);
        let on = read(&[
            ("OSS_SECURITY_LDAP_AUTHZ_DOMAINS", "jwt, cert,jwt"),
            ("OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS", "svc-*, ops"),
        ])
        .expect("valid")
        .expect("on")
        .authz
        .expect("authz");
        assert_eq!(on.kinds, vec![Kind::Jwt, Kind::Cert]);
        assert_eq!(on.ttl_millis, 3_600_000);
        assert_eq!(on.skip_users, vec!["svc-*", "ops"]);
        let many = vec!["n"; 65].join(",");
        for bad in [
            vec![("OSS_SECURITY_LDAP_AUTHZ_DOMAINS", "ldap")],
            vec![
                ("OSS_SECURITY_LDAP_AUTHZ_DOMAINS", "jwt"),
                ("OSS_SECURITY_LDAP_BIND_DN", ""),
            ],
            vec![
                ("OSS_SECURITY_LDAP_AUTHZ_DOMAINS", "jwt"),
                ("OSS_SECURITY_LDAP_AUTHZ_TTL_SECONDS", "59"),
            ],
            vec![
                ("OSS_SECURITY_LDAP_AUTHZ_DOMAINS", "jwt"),
                ("OSS_SECURITY_LDAP_AUTHZ_SKIP_USERS", many.as_str()),
            ],
        ] {
            assert!(read(&bad).is_err(), "{bad:?}");
        }
    }
}
