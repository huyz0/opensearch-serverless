//! Who a request is: HTTP basic credentials checked against the snapshot,
//! with a bounded bcrypt check ([ADR 0043](../../../docs/adr/0043-security-configuration-as-document-sets.md)).

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use oss_coordinator::security::{DomainKind, admissible, basic};
use oss_rest::Identity;

use crate::security_jwt::Jwt;
use crate::security_state::{Clock, SecurityState};

/// The most password checks that run at once; the next is refused.
pub const MAX_VERIFICATIONS: usize = 4;
/// Checks remembered as passed.
pub const MAX_CACHED: usize = 4096;
/// Wrong passwords for one user within the window before it is throttled.
pub const MAX_FAILURES: u32 = 5;
/// The failure window.
pub const FAILURE_WINDOW_MILLIS: u64 = 10_000;
/// Names whose failures are remembered.
const MAX_TRACKED: usize = 4096;
/// The highest bcrypt cost a stored hash may ask for; a higher one is
/// treated as a wrong password without being run.
const MAX_COST: u32 = 15;

pub use crate::security_guard::{AuthGuard, trust};

/// Why a request is not admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No credentials, a wrong password or an unknown user: all one answer.
    Unauthorized,
    /// Too many wrong passwords for the user, or every check slot busy.
    Throttled,
    /// The configuration cannot be read.
    Unavailable,
}

struct Passed {
    hash: String,
    /// The node's flush count when the check passed.
    flushes: u64,
}

/// A directory user's login that passed, and when.
struct Directed {
    identity: Arc<Identity>,
    at: u64,
    flushes: u64,
}

/// The directory logins that run at once, a pool of their own: a slow
/// directory must not take the slots stored users' checks run in.
const DIRECTORY_SLOTS: usize = 4;

/// How long a directory login is trusted, in milliseconds.
const DIRECTORY_TTL_MILLIS: u64 = 60_000;

/// Checks credentials against a [`SecurityState`].
pub struct Authenticator {
    state: Arc<SecurityState>,
    keys: RandomState,
    passed: Mutex<HashMap<(String, u64), Passed>>,
    failures: Mutex<HashMap<String, (u64, u32)>>,
    /// A hash checked in place of a missing user's, so an unknown name costs
    /// what a known one does.
    decoy: String,
    running: AtomicUsize,
    slots: usize,
    capacity: usize,
    clock: Clock,
    jwt: Option<Jwt>,
    /// Which stored domain kind the token domain answers to.
    jwt_kind: DomainKind,
    directory: Option<crate::security_ldap::Ldap>,
    directory_running: AtomicUsize,
    directory_passed: Mutex<HashMap<(String, u64), Directed>>,
    /// Password hashes checked against a stored user, remembered checks aside.
    checked: AtomicU64,
    /// Failed tokens in the current window: one shared bucket, so forged
    /// subjects grow nothing.
    token_failures: Mutex<HashMap<String, (u64, u32)>>,
    obo: Option<(
        Arc<crate::security_tokens::Obo>,
        Arc<crate::security_runtime::SecurityRuntime>,
    )>,
}

/// The cost a bcrypt hash asks for (`$2b$12$...`); past the cap when it is
/// not a hash at all.
fn cost_of(hash: &str) -> u32 {
    hash.split('$')
        .nth(2)
        .and_then(|c| c.parse().ok())
        .unwrap_or(u32::MAX)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A check slot, given back on drop.
struct Slot<'a>(&'a AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Authenticator {
    /// An authenticator over `state`.
    pub fn new(state: Arc<SecurityState>, clock: Clock) -> Self {
        Self {
            state,
            keys: RandomState::new(),
            passed: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            // The hash of a password nobody sends, at the default cost.
            decoy: bcrypt::hash("decoy", crate::security_route::DEFAULT_COST).unwrap_or_default(),
            running: AtomicUsize::new(0),
            slots: MAX_VERIFICATIONS,
            capacity: MAX_CACHED,
            clock,
            jwt: None,
            jwt_kind: DomainKind::Jwt,
            directory: None,
            directory_running: AtomicUsize::new(0),
            directory_passed: Mutex::new(HashMap::new()),
            checked: AtomicU64::new(0),
            token_failures: Mutex::new(HashMap::new()),
            obo: None,
        }
    }

    /// The current security configuration.
    ///
    /// # Errors
    ///
    /// [`Refusal::Unavailable`] when it cannot be read.
    pub fn config(&self) -> Result<Arc<oss_coordinator::security::Config>, Refusal> {
        self.state.config().map_err(|_| Refusal::Unavailable)
    }

    /// Whether a JSON Web Token domain is configured.
    pub fn has_jwt(&self) -> bool {
        self.jwt.is_some()
    }

    /// Accepts the tokens of `settings`' domain, if there is one. A provider's
    /// keys are fetched by a task this starts.
    #[must_use]
    pub fn with_domain(self, settings: Option<&crate::security_setting::JwtSettings>) -> Self {
        match settings {
            None => self,
            Some(s) => {
                let mut this = self;
                this.jwt_kind = match &s.keys {
                    crate::security_setting::Keys::Discovered(_) => DomainKind::Openid,
                    crate::security_setting::Keys::Fixed(_) => DomainKind::Jwt,
                };
                let now: crate::security_jwt::WallClock = Arc::new(crate::security_jwt::wall_secs);
                this.with_jwt(domain(s, &crate::security_fetch::http_fetch(), &now, true))
            }
        }
    }

    /// Checks basic credentials of names that are not stored users against `directory`.
    #[must_use]
    pub fn with_directory(mut self, directory: crate::security_ldap::Ldap) -> Self {
        self.directory = Some(directory);
        self
    }

    /// Accepts tokens signed with the domain's key.
    #[must_use]
    pub fn with_jwt(mut self, jwt: Jwt) -> Self {
        self.jwt = Some(jwt);
        self
    }

    /// Accepts on-behalf-of tokens signed with `obo`'s key while the cluster
    /// setting in `runtime` leaves them on.
    #[must_use]
    pub fn with_obo(
        mut self,
        obo: Arc<crate::security_tokens::Obo>,
        runtime: Arc<crate::security_runtime::SecurityRuntime>,
    ) -> Self {
        self.obo = Some((obo, runtime));
        self
    }

    /// Limits the checks that run at once to `slots` and the remembered
    /// passes to `capacity`, in place of the defaults.
    #[must_use]
    pub fn with_limits(mut self, slots: usize, capacity: usize) -> Self {
        self.slots = slots;
        self.capacity = capacity;
        self
    }

    /// How many passed checks are remembered.
    pub fn remembered(&self) -> usize {
        lock(&self.passed).len()
    }

    /// How many passwords were checked against a stored user's hash, which a
    /// remembered check skips: a measure of bcrypt work, for a test or a metric.
    pub fn checked(&self) -> u64 {
        self.checked.load(Ordering::SeqCst)
    }

    fn slot(&self) -> Option<Slot<'_>> {
        let before = self.running.fetch_add(1, Ordering::SeqCst);
        if before >= self.slots {
            self.running.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(&self.running))
    }

    fn throttled(&self, user: &str, now: u64) -> bool {
        lock(&self.failures).get(user).is_some_and(|(since, n)| {
            now.saturating_sub(*since) < FAILURE_WINDOW_MILLIS && *n >= MAX_FAILURES
        })
    }

    fn failed(&self, user: &str, now: u64) {
        let mut failures = lock(&self.failures);
        if failures.len() >= MAX_TRACKED && !failures.contains_key(user) {
            failures.retain(|_, (since, _)| now.saturating_sub(*since) < FAILURE_WINDOW_MILLIS);
            if failures.len() >= MAX_TRACKED {
                // Every tracked name is inside its window: none is dropped,
                // so no throttle is lost to a flood of new names.
                return;
            }
        }
        // ALLOC: one name, at most MAX_TRACKED of them.
        let entry = failures.entry(user.to_owned()).or_insert((now, 0));
        if now.saturating_sub(entry.0) >= FAILURE_WINDOW_MILLIS {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    /// The user `user` acts as when `password` is right.
    ///
    /// A password that passed is remembered, but a hit is only trusted while
    /// the stored user still exists with the hash it passed against, so a
    /// deleted user or a changed password stops working as soon as the
    /// snapshot moves. A wrong password is never remembered.
    ///
    /// # Errors
    ///
    /// [`Refusal`].
    pub fn authenticate(&self, user: &str, password: &str) -> Result<Arc<str>, Refusal> {
        // Taken before the check, so a flush while it runs is not missed.
        let flushes = self.state.flushes(user);
        let config = self.state.config().map_err(|_| Refusal::Unavailable)?;
        let now = (self.clock)();
        let stored = config.user(user).filter(|u| !u.hash.is_empty());
        let key = (user.to_owned(), self.keys.hash_one(password));
        if let Some(stored) = stored {
            let mut passed = lock(&self.passed);
            match passed.get(&key) {
                Some(p) if p.hash == stored.hash && p.flushes == flushes => {
                    return Ok(Arc::from(user));
                }
                Some(_) => {
                    passed.remove(&key);
                }
                None => {}
            }
        }
        if self.throttled(user, now) {
            return Err(Refusal::Throttled);
        }
        let slot = self.slot().ok_or(Refusal::Throttled)?;
        // A missing user is checked against the decoy: same cost, never right.
        let hash = stored.map_or(self.decoy.as_str(), |u| u.hash.as_str());
        if stored.is_some() {
            self.checked.fetch_add(1, Ordering::SeqCst);
        }
        let right = stored.is_some()
            && cost_of(hash) <= MAX_COST
            && bcrypt::verify(password, hash).unwrap_or(false);
        if stored.is_none() {
            let _ = bcrypt::verify(password, &self.decoy);
        }
        drop(slot);
        let Some(stored) = stored.filter(|_| right) else {
            self.failed(user, now);
            return Err(Refusal::Unauthorized);
        };
        let mut passed = lock(&self.passed);
        if passed.len() >= self.capacity {
            passed.clear();
        }
        passed.insert(
            key,
            Passed {
                hash: stored.hash.clone(),
                flushes,
            },
        );
        Ok(Arc::from(user))
    }

    /// Admits a bearer `token`, or says why not. A throttled bucket refuses
    /// before any signature is checked. API tokens are throttled by their id
    /// and every other token by one shared bucket, so a stranger's bad
    /// tokens cannot lock out the holders of API tokens.
    fn admit_token(&self, token: &str) -> Result<Arc<Identity>, Refusal> {
        let config = self.state.config().map_err(|_| Refusal::Unavailable)?;
        let now = (self.clock)();
        let key = crate::security_tokens::id_of(token).unwrap_or("");
        {
            let buckets = lock(&self.token_failures);
            if let Some((at, n)) = buckets.get(key)
                && now.saturating_sub(*at) < FAILURE_WINDOW_MILLIS
                && *n >= MAX_FAILURES
            {
                return Err(Refusal::Throttled);
            }
        }
        let slot = self.slot().ok_or(Refusal::Throttled)?;
        let admitted = self.check_token(&config, token);
        drop(slot);
        match admitted {
            Some(identity) => Ok(identity),
            None => {
                let mut buckets = lock(&self.token_failures);
                if buckets.len() >= MAX_CACHED && !buckets.contains_key(key) {
                    buckets.retain(|_, (at, _)| now.saturating_sub(*at) < FAILURE_WINDOW_MILLIS);
                }
                if buckets.len() < MAX_CACHED || buckets.contains_key(key) {
                    let bucket = buckets.entry(key.to_owned()).or_insert((now, 0));
                    if now.saturating_sub(bucket.0) >= FAILURE_WINDOW_MILLIS {
                        *bucket = (now, 0);
                    }
                    bucket.1 = bucket.1.saturating_add(1);
                }
                Err(Refusal::Unauthorized)
            }
        }
    }

    /// The identity `token` vouches for: an API token against the snapshot,
    /// an on-behalf-of token against its key, or a token of the external domain.
    fn check_token(
        &self,
        config: &oss_coordinator::security::Config,
        token: &str,
    ) -> Option<Arc<Identity>> {
        if crate::security_tokens::is_api(token) {
            return crate::security_tokens::admit(
                config,
                token,
                crate::security_audit::wall_millis(),
            );
        }
        if let Some((obo, runtime)) = &self.obo
            && runtime.current().obo_enabled
            && let Some(identity) = obo.verify(token)
        {
            return Some(identity);
        }
        let jwt = self.jwt.as_ref()?;
        let verified = jwt.verify(token);
        // A stored configuration may switch the token domain off, or skip a subject.
        let verified = verified.filter(|c| config.stored().allows(self.jwt_kind, Some(&c.subject)));
        verified
            .filter(|c| admissible(config, c))
            .map(|claims| Identity::token(Arc::from(claims.subject), claims.roles))
    }

    /// Admits `header`'s user, basic or bearer, or says why not.
    ///
    /// # Errors
    ///
    /// [`Refusal`].
    pub fn admit_identity(&self, header: Option<&str>) -> Result<Arc<Identity>, Refusal> {
        let bearer = header
            .and_then(|h| h.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim());
        match bearer {
            Some(token) => self.admit_token(token),
            None => self.admit_basic(header),
        }
    }

    /// Admits `header`'s basic user: a stored one against the stored set, any
    /// other against the directory when there is one.
    fn admit_basic(&self, header: Option<&str>) -> Result<Arc<Identity>, Refusal> {
        let (user, password) = header.and_then(basic).ok_or(Refusal::Unauthorized)?;
        let config = self.state.config().map_err(|_| Refusal::Unavailable)?;
        // The static administrator is no stored domain's: it signs in whatever is stored.
        if config.is_admin(user.as_str()) {
            return self.authenticate(&user, &password).map(Identity::stored);
        }
        if let Some(directory) = &self.directory
            && config.user(&user).is_none()
        {
            if !config.stored().allows(DomainKind::Ldap, Some(&user)) {
                return Err(Refusal::Unauthorized);
            }
            return self.admit_directory(directory, &config, &user, &password);
        }
        if !config.stored().allows(DomainKind::Basic, Some(&user)) {
            return Err(Refusal::Unauthorized);
        }
        self.authenticate(&user, &password).map(Identity::stored)
    }

    /// Admits `user` if the directory vouches for the password. An empty
    /// password never reaches the directory, a pass is remembered for a
    /// minute by name and keyed hash, and a failure counts toward the throttle.
    fn admit_directory(
        &self,
        directory: &crate::security_ldap::Ldap,
        config: &oss_coordinator::security::Config,
        user: &str,
        password: &str,
    ) -> Result<Arc<Identity>, Refusal> {
        // Taken before the directory is asked, so a flush while it runs is not missed.
        let flushes = self.state.flushes(user);
        let now = (self.clock)();
        if self.throttled(user, now) {
            return Err(Refusal::Throttled);
        }
        if password.is_empty() {
            self.failed(user, now);
            return Err(Refusal::Unauthorized);
        }
        let key = (user.to_owned(), self.keys.hash_one(password));
        {
            let mut passed = lock(&self.directory_passed);
            match passed.get(&key) {
                Some(p)
                    if now.saturating_sub(p.at) < DIRECTORY_TTL_MILLIS && p.flushes == flushes =>
                {
                    return Ok(Arc::clone(&p.identity));
                }
                Some(_) => {
                    passed.remove(&key);
                }
                None => {}
            }
        }
        let before = self.directory_running.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(&self.directory_running);
        if before >= DIRECTORY_SLOTS {
            return Err(Refusal::Throttled);
        }
        let login = directory.login(user, password);
        drop(slot);
        // A name that a stored user holds is never claimed by the directory.
        let Some(login) =
            login.filter(|l| config.user(&l.name).is_none() && !config.is_admin(l.name.as_str()))
        else {
            self.failed(user, now);
            return Err(Refusal::Unauthorized);
        };
        let identity = Identity::token(Arc::from(login.name), login.roles);
        let mut passed = lock(&self.directory_passed);
        if passed.len() >= self.capacity {
            passed.clear();
        }
        passed.insert(
            key,
            Directed {
                identity: Arc::clone(&identity),
                at: now,
                flushes,
            },
        );
        Ok(identity)
    }

    /// Admits `header`'s user or says why not.
    ///
    /// # Errors
    ///
    /// [`Refusal`].
    pub fn admit(&self, header: Option<&str>) -> Result<Arc<str>, Refusal> {
        let (user, password) = header.and_then(basic).ok_or(Refusal::Unauthorized)?;
        self.authenticate(&user, &password)
    }
}

/// The domain `settings` describe. With `start`, a provider's keys are
/// fetched by a task that starts now.
pub fn domain(
    settings: &crate::security_setting::JwtSettings,
    fetch: &crate::security_fetch::Fetch,
    now: &crate::security_jwt::WallClock,
    start: bool,
) -> Jwt {
    use crate::security_setting::Keys;
    match &settings.keys {
        Keys::Fixed(key) => Jwt::new(key.clone(), settings.rules.clone(), Arc::clone(now)),
        Keys::Discovered(discovery) => {
            let live = crate::security_oidc::Live::new(
                discovery.clone(),
                settings.rules.clone(),
                Arc::clone(fetch),
                Arc::clone(now),
            );
            if start {
                live.spawn();
            }
            Jwt::live(live, Arc::clone(now))
        }
    }
}
