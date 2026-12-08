//! Directory roles for users that other domains authenticated: a token, a trusted proxy or a
//! client certificate ([ADR 0143](../../../docs/adr/0143-ldap-gives-roles-to-users-of-other-domains.md)).
//!
//! A name is looked up at most once per TTL per node, a stale result is served while one
//! refresh runs, nobody waits on another request's lookup, lookups have four slots of their
//! own, and a failure to reach the directory skips every lookup on the node for a while.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_rest::Identity;

use crate::security_ldap::{Ldap, Lookup, MAX_ROLES};
use crate::security_state::{Clock, SecurityState};

/// The most names one node remembers.
pub const MAX_NAMES: usize = 4096;
/// The most name and role bytes one node remembers.
pub const MAX_ROLE_BYTES: usize = 4 << 20;
/// Lookups at once on one node.
pub const SLOTS: usize = 4;
/// How long a failure to reach the directory skips every lookup, in milliseconds.
pub const BREAKER_MILLIS: u64 = 10_000;

/// The domains whose users get directory roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A JSON Web Token signed by a configured key.
    Jwt,
    /// A token from an OpenID Connect provider.
    Openid,
    /// A trusted proxy's user.
    Proxy,
    /// A client certificate's attribute value.
    Cert,
    /// A client certificate's whole subject DN
    /// ([ADR 0144](../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md));
    /// looked up when `cert` is listed, never named by a setting.
    CertDn,
    /// A Kerberos principal (docs/adr/0192).
    Kerberos,
}

impl Kind {
    /// The kind a setting names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "jwt" => Self::Jwt,
            "openid" => Self::Openid,
            "proxy" => Self::Proxy,
            "cert" => Self::Cert,
            "kerberos" => Self::Kerberos,
            _ => return None,
        })
    }
}

/// The settings of the lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthzSettings {
    /// The domains whose users are looked up.
    pub kinds: Vec<Kind>,
    /// How long a result is fresh, in milliseconds; it is served stale up to twice that.
    pub ttl_millis: u64,
    /// Names never looked up: whole names with `*` and `?` wildcards.
    pub skip_users: Vec<String>,
}

/// What became of one request's lookup, as counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Fresh roles, cached or just read.
    Found,
    /// The directory knows no such name.
    Unknown,
    /// The last result, past its TTL or while another lookup ran.
    Stale,
    /// The lookup failed, or the breaker was open, and nothing was known.
    Failed,
    /// All slots were taken, or the name's lookup was already running, and nothing was known.
    Busy,
    /// The name is skipped, or its domain is not looked up.
    Skipped,
}

const OUTCOMES: usize = 6;

struct Entry {
    /// The roles found; `None` for a name the directory does not know.
    roles: Option<Arc<[String]>>,
    at: u64,
    used: u64,
    flushes: u64,
    running: bool,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    // ALLOC: at most MAX_NAMES entries of at most MAX_ROLE_BYTES name and role bytes in all.
    map: HashMap<(Kind, Box<str>), Entry>,
    bytes: usize,
}

/// The lookup and its cache.
pub struct DirectoryRoles {
    ldap: Arc<Ldap>,
    settings: AuthzSettings,
    state: Arc<SecurityState>,
    clock: Clock,
    cache: Mutex<Cache>,
    running: AtomicUsize,
    breaker_until: AtomicU64,
    counts: [AtomicU64; OUTCOMES],
}

/// Clears a name's running mark and gives back its slot, even on a panic.
struct Running<'a> {
    roles: &'a DirectoryRoles,
    key: (Kind, Box<str>),
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(e) = self.roles.lock().map.get_mut(&self.key) {
            e.running = false;
        }
        self.roles.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl DirectoryRoles {
    /// Lookups of `ldap` as `settings` say, flushed with `state`, timed by `clock`.
    #[must_use]
    pub fn new(
        ldap: Arc<Ldap>,
        settings: AuthzSettings,
        state: Arc<SecurityState>,
        clock: Clock,
    ) -> Self {
        Self {
            ldap,
            settings,
            state,
            clock,
            cache: Mutex::new(Cache::default()),
            running: AtomicUsize::new(0),
            breaker_until: AtomicU64::new(0),
            counts: Default::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many requests ended each way, in [`Outcome`] order.
    #[must_use]
    pub fn counts(&self) -> [u64; OUTCOMES] {
        std::array::from_fn(|i| self.counts[i].load(Ordering::SeqCst))
    }

    fn count(&self, outcome: Outcome) -> Outcome {
        let i = match outcome {
            Outcome::Found => 0,
            Outcome::Unknown => 1,
            Outcome::Stale => 2,
            Outcome::Failed => 3,
            Outcome::Busy => 4,
            Outcome::Skipped => 5,
        };
        if let Some(c) = self.counts.get(i) {
            c.fetch_add(1, Ordering::SeqCst);
        }
        outcome
    }

    /// `identity` with the directory roles of `name` added, when `kind` is looked up.
    pub fn enrich(&self, kind: Kind, name: &str, identity: Arc<Identity>) -> Arc<Identity> {
        match self.roles(kind, name) {
            (_, Some(roles)) => identity.with_roles(&roles, MAX_ROLES),
            (_, None) => identity,
        }
    }

    /// The roles to add for `name` and how they were had.
    pub fn roles(&self, kind: Kind, name: &str) -> (Outcome, Option<Arc<[String]>>) {
        let listed = match kind {
            Kind::CertDn => self.settings.kinds.contains(&Kind::Cert),
            other => self.settings.kinds.contains(&other),
        };
        // An attribute value shaped like a DN is never looked up, so it cannot stand in for a
        // whole-DN name under a DN-matching user search.
        let dn_shaped = kind == Kind::Cert && name.contains('=');
        if !listed || dn_shaped || self.settings.skip_users.iter().any(|p| wildcard(p, name)) {
            return (self.count(Outcome::Skipped), None);
        }
        let now = (self.clock)();
        let flushes = self.state.flushes(name);
        // ALLOC: one key of a bounded name, once a request for a looked-up user.
        let key = (kind, Box::<str>::from(name));
        let last = {
            let mut cache = self.lock();
            match cache.map.get_mut(&key) {
                Some(e) if e.flushes == flushes => {
                    e.used = now;
                    let age = now.saturating_sub(e.at);
                    if age < self.settings.ttl_millis && e.at != 0 {
                        let fresh = if e.roles.is_some() {
                            Outcome::Found
                        } else {
                            Outcome::Unknown
                        };
                        return (self.count(fresh), e.roles.clone());
                    }
                    let last = (age < self.settings.ttl_millis.saturating_mul(2))
                        .then(|| e.roles.clone())
                        .flatten();
                    if e.running {
                        return self.served(last, Outcome::Busy);
                    }
                    last
                }
                _ => None,
            }
        };
        if now < self.breaker_until.load(Ordering::SeqCst) {
            return self.served(last, Outcome::Failed);
        }
        if self.running.fetch_add(1, Ordering::SeqCst) >= SLOTS {
            self.running.fetch_sub(1, Ordering::SeqCst);
            return self.served(last, Outcome::Busy);
        }
        {
            let mut cache = self.lock();
            let e = cache.map.entry(key.clone()).or_insert(Entry {
                roles: None,
                at: 0,
                used: now,
                flushes,
                running: false,
                bytes: 0,
            });
            if e.running {
                drop(cache);
                self.running.fetch_sub(1, Ordering::SeqCst);
                return self.served(last, Outcome::Busy);
            }
            e.running = true;
        }
        let running = Running { roles: self, key };
        let answer = self.ldap.roles_of(name);
        let roles: Option<Arc<[String]>> = match answer {
            Lookup::Found(roles) => Some(roles.into()),
            Lookup::Unknown => None,
            Lookup::Failed => {
                self.breaker_until
                    .store(now.saturating_add(BREAKER_MILLIS), Ordering::SeqCst);
                eprintln!("security: the directory did not answer a role lookup; lookups pause");
                drop(running);
                return self.served(last, Outcome::Failed);
            }
        };
        self.store(&running.key, roles.clone(), now, flushes);
        drop(running);
        let outcome = if roles.is_some() {
            Outcome::Found
        } else {
            Outcome::Unknown
        };
        (self.count(outcome), roles)
    }

    /// The last result when there is one, counted as stale; else nothing, counted as `none`.
    fn served(
        &self,
        last: Option<Arc<[String]>>,
        none: Outcome,
    ) -> (Outcome, Option<Arc<[String]>>) {
        match last {
            Some(roles) => (self.count(Outcome::Stale), Some(roles)),
            None => (self.count(none), None),
        }
    }

    /// Remembers `roles` for `key`, evicting the least recently used names past the bounds.
    fn store(&self, key: &(Kind, Box<str>), roles: Option<Arc<[String]>>, now: u64, flushes: u64) {
        let bytes = key.1.len().saturating_add(
            roles
                .as_ref()
                .map_or(0, |r| r.iter().map(String::len).sum::<usize>()),
        );
        let mut cache = self.lock();
        let old = cache.map.get(key).map_or(0, |e| e.bytes);
        cache.bytes = cache.bytes.saturating_sub(old).saturating_add(bytes);
        if let Some(e) = cache.map.get_mut(key) {
            *e = Entry {
                roles,
                at: now,
                used: now,
                flushes,
                running: e.running,
                bytes,
            };
        }
        while cache.map.len() > MAX_NAMES || cache.bytes > MAX_ROLE_BYTES {
            let Some(oldest) = cache
                .map
                .iter()
                .filter(|(k, e)| !e.running && *k != key)
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(e) = cache.map.remove(&oldest) {
                cache.bytes = cache.bytes.saturating_sub(e.bytes);
            }
        }
    }
}

impl crate::security_auth::Authenticator {
    /// Adds directory roles to users of the domains `roles` looks up.
    #[must_use]
    pub fn with_directory_roles(mut self, roles: Arc<DirectoryRoles>) -> Self {
        self.directory_roles = Some(roles);
        self
    }

    /// `identity`, of domain `kind` and directory name `name`, with its directory roles
    /// added when that domain is looked up.
    #[must_use]
    pub fn with_roles_of(&self, kind: Kind, name: &str, identity: Arc<Identity>) -> Arc<Identity> {
        match &self.directory_roles {
            Some(roles) => roles.enrich(kind, name, identity),
            None => identity,
        }
    }

    /// The kind of the configured token domain.
    pub(crate) fn token_kind(&self) -> Kind {
        if self.jwt_kind == oss_coordinator::security::DomainKind::Openid {
            Kind::Openid
        } else {
            Kind::Jwt
        }
    }
}

/// Whether `name` is `pattern`, where `*` stands for any run of characters and `?` for one;
/// matched iteratively, so no pattern takes more than its length times the name's.
#[must_use]
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        match p.get(i) {
            Some('*') => {
                star = Some((i, j));
                i = i.saturating_add(1);
            }
            Some(c) if *c == '?' || Some(c) == n.get(j) => {
                i = i.saturating_add(1);
                j = j.saturating_add(1);
            }
            _ => match star {
                // A star takes one more character and the match starts over after it.
                Some((si, sj)) => {
                    i = si.saturating_add(1);
                    j = sj.saturating_add(1);
                    star = Some((si, j));
                }
                None => return false,
            },
        }
    }
    p.get(i..).unwrap_or_default().iter().all(|c| *c == '*')
}

#[cfg(test)]
#[path = "security_ldap_authz_tests.rs"]
mod tests;
