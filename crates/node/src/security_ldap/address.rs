//! A directory address and the list `OSS_SECURITY_LDAP_URL` holds
//! ([ADR 0094](../../../../docs/adr/0094-ldap-authentication-is-a-bounded-native-bind-and-search.md),
//! [ADR 0142](../../../../docs/adr/0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md)).

/// The most hosts one domain lists.
pub const MAX_HOSTS: usize = 4;

/// A directory address: `ldap://` or `ldaps://`, a host and a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// Whether the connection is TLS from the first byte (`ldaps://`).
    pub tls: bool,
    /// Whether an `ldap://` connection is raised to TLS by StartTLS before anything else.
    pub starttls: bool,
    /// The host.
    pub host: String,
    /// The port.
    pub port: u16,
}

impl Address {
    /// Reads `url` with no StartTLS; `ldap://` is only for a loopback host.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong.
    pub fn parse(url: &str) -> Result<Self, String> {
        Self::parse_with(url, false)
    }

    /// Reads `url`; with `starttls`, an `ldap://` host need not be loopback and `ldaps://`
    /// is refused.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong.
    pub fn parse_with(url: &str, starttls: bool) -> Result<Self, String> {
        let (tls, rest) = if let Some(rest) = url.strip_prefix("ldaps://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("ldap://") {
            (false, rest)
        } else {
            return Err(
                "OSS_SECURITY_LDAP_URL is ldaps://host[:port], or ldap:// to loopback".to_owned(),
            );
        };
        if tls && starttls {
            return Err("OSS_SECURITY_LDAP_STARTTLS is for ldap://, not ldaps://".to_owned());
        }
        let rest = rest.trim_end_matches('/');
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (
                h,
                p.parse::<u16>().map_err(|_| {
                    "OSS_SECURITY_LDAP_URL has a port that is not a number".to_owned()
                })?,
            ),
            _ => (rest, if tls { 636 } else { 389 }),
        };
        let host = host.trim_matches(['[', ']']);
        if host.is_empty() || host.contains(['/', '@', ' ']) {
            return Err("OSS_SECURITY_LDAP_URL names no host".to_owned());
        }
        if !tls && !starttls && !is_loopback(host) {
            return Err(
                "OSS_SECURITY_LDAP_URL: ldap:// is for loopback only; use ldaps:// or StartTLS"
                    .to_owned(),
            );
        }
        Ok(Self {
            tls,
            starttls,
            // ALLOC: one address, once, at start.
            host: host.to_owned(),
            port,
        })
    }

    /// Reads a comma-separated list of 1 to [`MAX_HOSTS`] URLs of one scheme.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong.
    pub fn parse_list(urls: &str, starttls: bool) -> Result<Vec<Self>, String> {
        // ALLOC: at most MAX_HOSTS addresses, once, at start.
        let list: Vec<Self> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(|u| Self::parse_with(u, starttls))
            .collect::<Result<_, _>>()?;
        if list.is_empty() || list.len() > MAX_HOSTS {
            return Err(format!(
                "OSS_SECURITY_LDAP_URL lists 1 to {MAX_HOSTS} hosts"
            ));
        }
        if list.iter().any(|a| a.tls != list[0].tls) {
            return Err("OSS_SECURITY_LDAP_URL mixes ldap:// and ldaps://".to_owned());
        }
        Ok(list)
    }

    /// Whether a plain connection may go to `ip` from this address: only with StartTLS or to
    /// a loopback address.
    #[must_use]
    pub fn plain_allowed(&self, ip: std::net::IpAddr) -> bool {
        self.tls || self.starttls || ip.is_loopback()
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-complete AC-37
    #[test]
    fn plain_ldap_is_loopback_only() {
        for ok in [
            "ldap://127.0.0.1:3389",
            "ldap://localhost",
            "ldap://[::1]:389/",
            "ldaps://dir.example.org",
        ] {
            assert!(Address::parse(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            Address::parse("ldaps://dir.example.org").expect("ok").port,
            636
        );
        assert_eq!(Address::parse("ldap://localhost").expect("ok").port, 389);
        assert_eq!(Address::parse("ldaps://dir:1636").expect("ok").port, 1636);
        for bad in [
            "ldap://dir.example.org",
            "ldap://10.0.0.5:389",
            "http://localhost",
            "ldaps://",
            "ldaps://user@host",
            "ldaps://host:port",
            "dir.example.org",
        ] {
            assert!(Address::parse(bad).is_err(), "{bad}");
        }
    }

    // docs/specs/security-parity AC-30, AC-31
    #[test]
    fn starttls_opens_plain_hosts_and_a_list_holds_up_to_four_of_one_scheme() {
        let dir = Address::parse_with("ldap://dir.example.org", true).expect("starttls");
        assert!(dir.starttls && !dir.tls && dir.port == 389);
        assert!(Address::parse_with("ldaps://dir.example.org", true).is_err());
        assert!(dir.plain_allowed("10.0.0.5".parse().expect("ip")));
        let loopback_only = Address::parse("ldap://127.0.0.1").expect("loopback");
        assert!(!loopback_only.plain_allowed("10.0.0.5".parse().expect("ip")));
        let two = Address::parse_list("ldaps://a, ldaps://b:1636", false).expect("two");
        assert_eq!(
            (two.len(), two[1].host.as_str(), two[1].port),
            (2, "b", 1636)
        );
        for bad in [
            "",
            " , ",
            "ldaps://a,ldaps://b,ldaps://c,ldaps://d,ldaps://e",
            "ldaps://a,ldap://127.0.0.1",
        ] {
            assert!(Address::parse_list(bad, false).is_err(), "{bad}");
        }
    }
}
