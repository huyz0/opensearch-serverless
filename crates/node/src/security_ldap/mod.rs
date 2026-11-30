//! Authenticating basic credentials against an LDAP directory
//! ([ADR 0094](../../../docs/adr/0094-ldap-authentication-is-a-bounded-native-bind-and-search.md)).
//!
//! One login is one connection: bind as the service account, find the user,
//! bind as the user with the password, read the user's groups, drop the
//! connection. Every failure is `None`; the caller makes it the one `401`.

pub mod ber;
mod client;
pub mod filter;

use std::sync::Arc;

use rustls::ClientConfig;

pub use client::{Address, Entry, MAX_ANSWER_BYTES, Session, TIMEOUT};

/// The most role entries read for one user.
pub const MAX_ROLES: usize = 100;
/// The most bytes of a role or a name.
pub const MAX_NAME_BYTES: usize = 256;

/// Where the directory is and how to search it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LdapSettings {
    /// The directory.
    pub address: Address,
    /// The service account's DN; anonymous when absent.
    pub bind_dn: Option<String>,
    /// The service account's password.
    pub bind_password: String,
    /// Where users are searched.
    pub user_base: String,
    /// The user filter; `{0}` is the login name.
    pub user_search: String,
    /// The attribute that names the user.
    pub username_attribute: String,
    /// Where groups are searched; none means no roles are read.
    pub role_base: Option<String>,
    /// The group filter; `{0}` is the user's DN.
    pub role_search: String,
    /// The attribute that names the group.
    pub role_name: String,
    /// Certificate authorities trusted beside the public web roots.
    pub ca: Vec<rustls::pki_types::CertificateDer<'static>>,
}

/// A user the directory vouches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// The user's name.
    pub name: String,
    /// The backend roles, from the user's groups.
    pub roles: Vec<String>,
}

/// A configured directory.
pub struct Ldap {
    settings: LdapSettings,
    tls: Option<Arc<ClientConfig>>,
}

fn clean(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

impl Ldap {
    /// A client for `settings`.
    ///
    /// # Errors
    ///
    /// A message when a filter template is not a filter or TLS cannot start.
    pub fn new(settings: LdapSettings) -> Result<Self, String> {
        let bad = |what: &str| format!("{what} is not an LDAP filter");
        if filter::encode(&filter::fill(&settings.user_search, "x")).is_none() {
            return Err(bad("OSS_SECURITY_LDAP_USER_SEARCH"));
        }
        if filter::encode(&filter::fill(&settings.role_search, "x")).is_none() {
            return Err(bad("OSS_SECURITY_LDAP_ROLE_SEARCH"));
        }
        let tls = if settings.address.tls {
            Some(client::tls_config(&settings.ca).ok_or("LDAP TLS cannot start")?)
        } else {
            None
        };
        Ok(Self { settings, tls })
    }

    /// The directory's address as written.
    #[must_use]
    pub fn settings(&self) -> &LdapSettings {
        &self.settings
    }

    fn service_bind(&self, session: &mut Session) -> bool {
        match &self.settings.bind_dn {
            Some(dn) => session.bind(dn, &self.settings.bind_password),
            None => true,
        }
    }

    /// `name` with `password`, or `None` for any reason at all.
    #[must_use]
    pub fn login(&self, name: &str, password: &str) -> Option<Login> {
        // An empty password is an anonymous bind, which succeeds.
        if password.is_empty() || !clean(name) {
            return None;
        }
        let s = &self.settings;
        let mut session = Session::connect(&s.address, self.tls.as_ref())?;
        if !self.service_bind(&mut session) {
            return None;
        }
        let find = filter::encode(&filter::fill(&s.user_search, name))?;
        let mut found = session.search(&s.user_base, &find, &[&s.username_attribute], 2)?;
        if found.len() != 1 {
            return None;
        }
        let user = found.pop()?;
        if user.dn.is_empty() || !session.bind(&user.dn, password) {
            return None;
        }
        let shown = user.first(&s.username_attribute).unwrap_or(name);
        if !clean(shown) {
            return None;
        }
        // ALLOC: one name, once a login.
        let shown = shown.to_owned();
        // ALLOC: at most MAX_ROLES roles of at most MAX_NAME_BYTES.
        let mut roles = Vec::new();
        if let Some(base) = &s.role_base {
            // Back to the service account: the user may not read the groups.
            if !(self.service_bind(&mut session) && (s.bind_dn.is_some() || session.bind("", ""))) {
                return None;
            }
            let find = filter::encode(&filter::fill(&s.role_search, &user.dn))?;
            let groups =
                session.search(base, &find, &[&s.role_name], u32::try_from(MAX_ROLES).ok()?)?;
            for group in groups.iter().take(MAX_ROLES) {
                if let Some(role) = group.first(&s.role_name).filter(|r| clean(r)) {
                    roles.push(role.to_owned());
                }
            }
        }
        Some(Login { name: shown, roles })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> LdapSettings {
        LdapSettings {
            address: Address::parse("ldap://127.0.0.1:3389").expect("loopback"),
            bind_dn: None,
            bind_password: String::new(),
            user_base: "dc=x".to_owned(),
            user_search: "(uid={0})".to_owned(),
            username_attribute: "uid".to_owned(),
            role_base: None,
            role_search: "(member={0})".to_owned(),
            role_name: "cn".to_owned(),
            ca: Vec::new(),
        }
    }

    #[test]
    fn a_template_that_is_not_a_filter_is_refused_at_start() {
        assert!(Ldap::new(settings()).is_ok());
        let mut s = settings();
        s.user_search = "(uid={0}".to_owned();
        assert!(Ldap::new(s).err().expect("refused").contains("USER_SEARCH"));
        let mut s = settings();
        s.role_search = "member={0}".to_owned();
        assert!(Ldap::new(s).err().expect("refused").contains("ROLE_SEARCH"));
    }

    #[test]
    fn an_empty_password_or_an_unclean_name_never_connects() {
        let ldap = Ldap::new(settings()).expect("settings");
        // The port is closed: a call would be slow or fail, but these return first.
        assert_eq!(ldap.login("alice", ""), None);
        assert_eq!(ldap.login("", "pw"), None);
        assert_eq!(ldap.login("al\nice", "pw"), None);
        assert_eq!(ldap.login(&"a".repeat(MAX_NAME_BYTES + 1), "pw"), None);
    }
}
