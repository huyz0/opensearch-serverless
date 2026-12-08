//! Authenticating basic credentials against an LDAP directory
//! ([ADR 0094](../../../docs/adr/0094-ldap-authentication-is-a-bounded-native-bind-and-search.md)).
//!
//! One login is one connection: bind as the service account, find the user,
//! bind as the user with the password, read the user's groups, drop the
//! connection. Every failure is `None`; the caller makes it the one `401`.

mod address;
pub mod ber;
mod client;
pub mod dn;
pub mod filter;
mod roles;

use std::sync::Arc;
use std::time::Instant;

use rustls::ClientConfig;

pub use address::MAX_HOSTS;
pub use client::{Address, Entry, MAX_ANSWER_BYTES, Session, TIMEOUT};
pub use roles::MAX_ROLE_SEARCHES;

/// The most role entries read for one user.
pub const MAX_ROLES: usize = 100;
/// The most bytes of a role or a name.
pub const MAX_NAME_BYTES: usize = 256;

/// Where the directory is and how to search it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LdapSettings {
    /// The directory's hosts, tried in order until one serves the login.
    pub addresses: Vec<Address>,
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
    /// The attribute that names the group; `dn` names it by its whole DN.
    pub role_name: String,
    /// An attribute of the user entry whose values are roles or group DNs (`memberOf`).
    pub user_role_attribute: Option<String>,
    /// How many rounds of groups' own groups are read; 0 reads none.
    pub nested_depth: u8,
    /// Directory roles for users of other domains; none when not configured.
    pub authz: Option<crate::security_ldap_authz::AuthzSettings>,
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

/// What the directory says of a name looked up for its roles alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// One entry, and its roles.
    Found(Vec<String>),
    /// No entry, or more than one.
    Unknown,
    /// No host served the lookup, or an answer failed: the directory could not say.
    Failed,
}

/// A configured directory.
pub struct Ldap {
    settings: LdapSettings,
    tls: Option<Arc<ClientConfig>>,
}

pub(crate) fn clean(name: &str) -> bool {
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
            return Err(bad("serverless.security.authn.ldap.user_search"));
        }
        if filter::encode(&filter::fill(&settings.role_search, "x")).is_none() {
            return Err(bad("serverless.security.authn.ldap.role_search"));
        }
        let tls = if settings.addresses.iter().any(|a| a.tls || a.starttls) {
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

    /// The service account's bind: its result code, `0` when there is no account to bind.
    fn service_bind(&self, session: &mut Session) -> Option<u32> {
        match &self.settings.bind_dn {
            Some(dn) => session.bind_code(dn, &self.settings.bind_password),
            None => Some(0),
        }
    }

    /// A session bound as the service account, from the first host that serves one by
    /// `deadline`. Each host gets an equal share of what is left; a host that cannot be
    /// reached, fails TLS, gives no answer in its share or answers busy, unavailable or
    /// unwilling (51 to 53) gives way to the next; any other answer is final.
    fn open(&self, deadline: Instant) -> Option<Session> {
        let hosts = &self.settings.addresses;
        for (i, address) in hosts.iter().enumerate() {
            let now = Instant::now();
            let left = deadline.checked_duration_since(now)?;
            let share = left.checked_div(u32::try_from(hosts.len().checked_sub(i)?).ok()?)?;
            let Some(mut session) =
                Session::connect(address, self.tls.as_ref(), now.checked_add(share)?)
            else {
                continue;
            };
            match self.service_bind(&mut session) {
                Some(0) => {
                    session.set_deadline(deadline);
                    return Some(session);
                }
                None | Some(51..=53) => {}
                Some(_) => return None,
            }
        }
        None
    }

    /// The roles of `name`, found under the service account with no user bind, for a user
    /// another domain authenticated
    /// ([ADR 0143](../../../../docs/adr/0143-ldap-gives-roles-to-users-of-other-domains.md)).
    #[must_use]
    pub fn roles_of(&self, name: &str) -> Lookup {
        if !clean(name) {
            return Lookup::Unknown;
        }
        let s = &self.settings;
        let Some(deadline) = Instant::now().checked_add(TIMEOUT) else {
            return Lookup::Failed;
        };
        let Some(mut session) = self.open(deadline) else {
            return Lookup::Failed;
        };
        let Some(find) = filter::encode(&filter::fill(&s.user_search, name)) else {
            return Lookup::Unknown;
        };
        let mut wanted = vec![s.username_attribute.as_str()];
        wanted.extend(s.user_role_attribute.as_deref());
        let Some(mut found) = session.search(&s.user_base, &find, &wanted, 2) else {
            return Lookup::Failed;
        };
        let Some(user) = found.pop().filter(|_| found.is_empty()) else {
            return Lookup::Unknown;
        };
        match roles::of(s, &mut session, &user, |_| true) {
            Some(roles) => Lookup::Found(roles),
            None => Lookup::Failed,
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
        let mut session = self.open(Instant::now().checked_add(TIMEOUT)?)?;
        let find = filter::encode(&filter::fill(&s.user_search, name))?;
        let mut wanted = vec![s.username_attribute.as_str()];
        wanted.extend(s.user_role_attribute.as_deref());
        let mut found = session.search(&s.user_base, &find, &wanted, 2)?;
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
        // Back to the service account: the user may not read the groups.
        let rebind = |session: &mut Session| {
            self.service_bind(session) == Some(0) && (s.bind_dn.is_some() || session.bind("", ""))
        };
        let roles = roles::of(s, &mut session, &user, rebind)?;
        Some(Login { name: shown, roles })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> LdapSettings {
        LdapSettings {
            addresses: vec![Address::parse("ldap://127.0.0.1:3389").expect("loopback")],
            bind_dn: None,
            bind_password: String::new(),
            user_base: "dc=x".to_owned(),
            user_search: "(uid={0})".to_owned(),
            username_attribute: "uid".to_owned(),
            role_base: None,
            role_search: "(member={0})".to_owned(),
            role_name: "cn".to_owned(),
            user_role_attribute: None,
            nested_depth: 0,
            authz: None,
            ca: Vec::new(),
        }
    }

    #[test]
    fn a_template_that_is_not_a_filter_is_refused_at_start() {
        assert!(Ldap::new(settings()).is_ok());
        let mut s = settings();
        s.user_search = "(uid={0}".to_owned();
        assert!(Ldap::new(s).err().expect("refused").contains("user_search"));
        let mut s = settings();
        s.role_search = "member={0}".to_owned();
        assert!(Ldap::new(s).err().expect("refused").contains("role_search"));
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
