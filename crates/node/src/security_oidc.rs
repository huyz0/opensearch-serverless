//! The signing keys of an OpenID Connect provider, kept fresh by a background
//! task and read by the request path without any call out
//! ([ADR 0093](../../../docs/adr/0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use oss_coordinator::security::Rules;
use oss_doc::mapping::json::{Json, parse};

use crate::security_fetch::Fetch;
use crate::security_jwks::{Keyed, keys};
use crate::security_jwt::WallClock;

/// The fewest seconds between two requests to refresh, whatever asks.
pub const ASK_INTERVAL_SECS: u64 = 60;
/// Seconds without a refresh after which the keys are dropped.
pub const MAX_STALE_SECS: u64 = 24 * 60 * 60;

/// Where the provider is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    /// The discovery document's URL.
    pub url: String,
    /// The key set's address, when not the document's `jwks_uri`.
    pub jwks_uri: Option<String>,
    /// Seconds between refreshes.
    pub refresh_secs: u64,
}

/// The keys held and the rules that go with them (the issuer is the
/// provider's own).
#[derive(Debug)]
pub struct KeySet {
    /// The signing keys.
    pub keys: Vec<Keyed>,
    /// What a token must say, with the provider's issuer.
    pub rules: Rules,
}

/// The live keys of one provider.
pub struct Live {
    discovery: Discovery,
    base: Rules,
    fetch: Fetch,
    now: WallClock,
    set: RwLock<Arc<KeySet>>,
    last_ok: AtomicU64,
    last_ask: AtomicU64,
    asks: AtomicU64,
    error: Mutex<Option<String>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Live {
    /// Keys for the provider at `discovery`, empty until the first refresh
    /// succeeds. `base` holds the rules the node sets (subject and roles
    /// keys, audience, skew).
    #[must_use]
    pub fn new(discovery: Discovery, base: Rules, fetch: Fetch, now: WallClock) -> Arc<Self> {
        let started = now();
        Arc::new(Self {
            set: RwLock::new(Arc::new(KeySet {
                keys: Vec::new(),
                rules: base.clone(),
            })),
            discovery,
            base,
            fetch,
            now,
            last_ok: AtomicU64::new(started),
            last_ask: AtomicU64::new(0),
            asks: AtomicU64::new(0),
            error: Mutex::new(None),
            wake: Arc::new((Mutex::new(false), Condvar::new())),
        })
    }

    /// The rules the node set.
    #[must_use]
    pub fn rules(&self) -> &Rules {
        &self.base
    }

    /// The discovery URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.discovery.url
    }

    /// The keys held now.
    #[must_use]
    pub fn current(&self) -> Arc<KeySet> {
        Arc::clone(
            &self
                .set
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// How many times the request path has asked for a refresh.
    #[must_use]
    pub fn asks(&self) -> u64 {
        self.asks.load(Ordering::SeqCst)
    }

    /// Why the last refresh failed, if it did.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Asks the task to refresh, at most once in [`ASK_INTERVAL_SECS`]. Makes
    /// no request itself.
    pub fn ask(&self, now: u64) {
        let last = self.last_ask.load(Ordering::SeqCst);
        if last != 0 && now.saturating_sub(last) < ASK_INTERVAL_SECS {
            return;
        }
        if self
            .last_ask
            .compare_exchange(last, now.max(1), Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        self.asks.fetch_add(1, Ordering::SeqCst);
        let (flag, cv) = &*self.wake;
        *flag
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        cv.notify_one();
    }

    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        (self.fetch)(url)
    }

    fn fetch_set(&self) -> Result<KeySet, String> {
        let doc = parse(&self.get(&self.discovery.url)?)
            .map_err(|_| "the discovery document is not JSON".to_owned())?;
        let issuer = match doc.get("issuer") {
            Some(Json::Str(i)) if !i.is_empty() => i.clone(),
            _ => return Err("the discovery document names no issuer".to_owned()),
        };
        let uri = match (&self.discovery.jwks_uri, doc.get("jwks_uri")) {
            (Some(uri), _) => uri.clone(),
            // A document may not send the node to a loopback service of its own
            // choosing: its address is https, unless the operator's own
            // discovery URL is loopback http.
            (None, Some(Json::Str(uri)))
                if uri.starts_with("https://") || self.discovery.url.starts_with("http://") =>
            {
                uri.clone()
            }
            (None, Some(Json::Str(_))) => {
                return Err("the discovery document's jwks_uri is not https".to_owned());
            }
            _ => return Err("the discovery document names no jwks_uri".to_owned()),
        };
        let keys = keys(&self.get(&uri)?);
        if keys.is_empty() {
            return Err("the key set holds no signing key".to_owned());
        }
        let mut rules = self.base.clone();
        rules.issuer = Some(issuer);
        Ok(KeySet { keys, rules })
    }

    /// Fetches the discovery document and the key set and replaces the keys
    /// held. A failure keeps the last good keys, unless they are older than
    /// [`MAX_STALE_SECS`], when they are dropped.
    ///
    /// # Errors
    ///
    /// Why the fetch failed.
    pub fn refresh(&self) -> Result<(), String> {
        let now = (self.now)();
        let result = self.fetch_set();
        let mut error = self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(set) => {
                *self
                    .set
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(set);
                self.last_ok.store(now, Ordering::SeqCst);
                *error = None;
                Ok(())
            }
            Err(e) => {
                if now.saturating_sub(self.last_ok.load(Ordering::SeqCst)) >= MAX_STALE_SECS {
                    *self
                        .set
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(KeySet {
                        keys: Vec::new(),
                        rules: self.base.clone(),
                    });
                }
                *error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Starts the task that refreshes now, then every `refresh_secs` (at
    /// least 30) or when asked. It ends when the last handle is dropped.
    pub fn spawn(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        let every = Duration::from_secs(self.discovery.refresh_secs.max(30));
        let started = std::thread::Builder::new()
            .name("oss-oidc-keys".to_owned())
            .spawn(move || {
                loop {
                    let Some(live) = weak.upgrade() else { return };
                    let _ = live.refresh();
                    drop(live);
                    let (flag, cv) = &*wake;
                    let mut asked = flag
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Until the interval passes or someone asks; a spurious wakeup waits on.
                    asked = cv
                        .wait_timeout_while(asked, every, |asked| !*asked)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                    *asked = false;
                }
            });
        // A node that cannot start the task serves basic only, as when the provider is down.
        if let Err(e) = started {
            *self
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const FIXTURE: &str = include_str!("../../../fixtures/security-oidc/oidc.json");

    fn live(discovery: &str, jwks_uri: Option<&str>) -> (Arc<Live>, Arc<AtomicUsize>) {
        let v: serde_json::Value = serde_json::from_str(FIXTURE).expect("fixture");
        let (keys, discovery) = (v["jwks_initial"].to_string(), discovery.to_owned());
        let gets = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&gets);
        let fetch: Fetch = Arc::new(move |url| {
            counted.fetch_add(1, Ordering::SeqCst);
            match url {
                "https://idp/d" => Ok(discovery.clone().into_bytes()),
                "https://idp/keys" | "https://idp/other" => Ok(keys.clone().into_bytes()),
                _ => Err("404".to_owned()),
            }
        });
        let d = Discovery {
            url: "https://idp/d".to_owned(),
            jwks_uri: jwks_uri.map(str::to_owned),
            refresh_secs: 600,
        };
        (
            Live::new(d, Rules::default(), fetch, Arc::new(|| 100)),
            gets,
        )
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn a_document_may_not_name_a_plain_http_key_set_under_an_https_url() {
        let (l, _) = live(
            r#"{"issuer":"https://idp","jwks_uri":"http://127.0.0.1/keys"}"#,
            None,
        );
        assert!(l.refresh().expect_err("refused").contains("not https"));
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn a_discovery_document_without_a_jwks_uri_is_refused() {
        let (l, _) = live(r#"{"issuer":"https://idp"}"#, None);
        assert!(l.refresh().expect_err("refused").contains("jwks_uri"));
        assert!(l.current().keys.is_empty());
        // The setting stands in for the document's address.
        let (l, _) = live(r#"{"issuer":"https://idp"}"#, Some("https://idp/other"));
        l.refresh().expect("the setting names it");
        assert_eq!(l.current().keys.len(), 2);
    }

    #[test]
    fn a_discovery_document_must_name_an_issuer_and_be_json() {
        for doc in [
            r#"{"jwks_uri":"https://idp/keys"}"#,
            r#"{"issuer":"","jwks_uri":"https://idp/keys"}"#,
            "not json",
        ] {
            let (l, _) = live(doc, None);
            assert!(l.refresh().is_err(), "{doc}");
        }
    }

    #[test]
    fn a_refresh_takes_the_issuer_from_the_document() {
        let (l, gets) = live(
            r#"{"issuer":"https://idp","jwks_uri":"https://idp/keys"}"#,
            None,
        );
        l.refresh().expect("fetched");
        assert_eq!(l.current().rules.issuer.as_deref(), Some("https://idp"));
        assert_eq!(
            gets.load(Ordering::SeqCst),
            2,
            "one discovery and one key set"
        );
        assert_eq!(l.last_error(), None);
    }

    // docs/specs/security-complete AC-28
    #[test]
    fn the_task_fetches_at_start_and_again_when_asked() {
        let (l, gets) = live(
            r#"{"issuer":"https://idp","jwks_uri":"https://idp/keys"}"#,
            None,
        );
        l.spawn();
        let wait = |n: usize| {
            for _ in 0..500 {
                if gets.load(Ordering::SeqCst) >= n {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("fewer than {n} fetches");
        };
        wait(2);
        assert_eq!(l.current().keys.len(), 2);
        l.ask(1000);
        wait(4);
    }
}
