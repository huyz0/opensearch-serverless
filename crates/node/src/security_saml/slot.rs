//! The SAML domain a node serves now, rebuilt when its `plugins.security.saml.*` settings
//! change (docs/adr/0146). A rebuilt domain for the same IdP replaces the one in force only once
//! it holds metadata, so an edit such as a new roles key never opens a gap in which every login
//! fails; one for another IdP replaces it at once, so a replaced IdP is never trusted a moment
//! longer. Settings that make no domain, and removing them, turn SAML off. Requests read one
//! lock and clone one `Arc`.

use std::sync::{Arc, Mutex, PoisonError, RwLock};

use super::service::Saml;
use crate::security_fetch::Fetch;
use crate::security_jwt::WallClock;
use crate::security_setting::saml::{SamlBoot, saml_settings};

/// Makes the metadata fetch for a domain, given whether it may reach private addresses.
pub type FetchFor = Arc<dyn Fn(bool) -> Fetch + Send + Sync>;

#[derive(Default)]
struct State {
    /// The settings the last build was made from.
    built: Option<Vec<(String, String)>>,
    current: Option<Arc<Saml>>,
    /// A rebuilt domain waiting for its metadata.
    pending: Option<Arc<Saml>>,
    error: Option<String>,
}

/// The node's SAML domain, if any.
pub struct SamlSlot {
    boot: SamlBoot,
    fetch: FetchFor,
    now: WallClock,
    state: RwLock<State>,
    /// Held while settings are followed, so two followers cannot finish out of order.
    following: Mutex<()>,
}

impl SamlSlot {
    /// A slot with no domain until [`SamlSlot::sync`] is given settings.
    #[must_use]
    pub fn new(boot: SamlBoot, fetch: FetchFor, now: WallClock) -> Arc<Self> {
        Arc::new(Self {
            boot,
            fetch,
            now,
            state: RwLock::default(),
            following: Mutex::new(()),
        })
    }

    /// A slot that serves `saml` and is never rebuilt, as a test sets one up.
    #[must_use]
    pub fn fixed(saml: Arc<Saml>) -> Arc<Self> {
        let slot = Self::new(
            SamlBoot::default(),
            Arc::new(|_| Arc::new(|_| Err("not fetched".to_owned()))),
            Arc::new(|| 0),
        );
        let mut state = slot.state.write().unwrap_or_else(PoisonError::into_inner);
        state.current = Some(saml);
        state.built = Some(Vec::new());
        drop(state);
        slot
    }

    /// The domain in force, promoting a rebuilt one whose metadata has arrived.
    #[must_use]
    pub fn current(&self) -> Option<Arc<Saml>> {
        {
            let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
            match &state.pending {
                Some(p) if p.live().current().is_some() => {}
                _ => return state.current.clone(),
            }
        }
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if state
            .pending
            .as_ref()
            .is_some_and(|p| p.live().current().is_some())
        {
            state.current = state.pending.take();
        }
        state.current.clone()
    }

    /// Why the last settings did not make a domain, or its metadata did not load.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let fetch = state
            .pending
            .as_ref()
            .or(state.current.as_ref())
            .and_then(|s| s.live().last_error());
        state.error.clone().or(fetch)
    }

    /// Follows `held`, the `plugins.security.saml.*` pairs; see [`SamlSlot::follow`].
    pub fn sync(&self, held: &[(String, String)]) {
        self.follow(&|| held.to_vec());
    }

    /// Follows the pairs `latest` gives, read while no other follower runs, so the settings
    /// last put in force are the ones followed: nothing when they are what the domain was
    /// built from; otherwise a new domain, started.
    pub fn follow(&self, latest: &dyn Fn() -> Vec<(String, String)>) {
        let _one = self
            .following
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let held = latest();
        let before = {
            let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
            if state.built.as_ref() == Some(&held) {
                return;
            }
            state.current.clone()
        };
        let get = |key: &str| {
            held.iter()
                .find(|(k, _)| k == key)
                // ALLOC: one value, when the settings changed.
                .map(|(_, v)| v.clone())
        };
        let built = saml_settings(&get, &self.boot).and_then(|settings| {
            settings
                .map(|s| {
                    let fetch = (self.fetch)(s.allow_private);
                    Saml::after(s, fetch, Arc::clone(&self.now), before.as_deref())
                })
                .transpose()
        });
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        state.built = Some(held);
        state.pending = None;
        match built {
            Ok(None) => {
                state.current = None;
                state.error = None;
            }
            Ok(Some(saml)) => {
                saml.start();
                state.error = None;
                let same_idp = state
                    .current
                    .as_ref()
                    .is_some_and(|c| c.idp() == saml.idp());
                if same_idp && saml.live().current().is_none() {
                    state.pending = Some(saml);
                } else {
                    state.current = Some(saml);
                }
            }
            Err(why) => {
                oss_obs::warn!(
                    "cluster settings refused; SAML is off on this node",
                    why = &why.to_string()
                );
                state.current = None;
                state.error = Some(why);
            }
        }
    }
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;
