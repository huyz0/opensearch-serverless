//! The SAML domain a node runs: the exchange behind `api/authtoken`, the challenge of a 401,
//! the check of an exchanged token, and the logout URL of `authinfo`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_coordinator::security::Rules;

use super::exchange::{Bad, Replay, acs_url, posted};
use super::live::Live;
use super::request::{Logout, Sp, authn_request, challenge, logout_request, new_id, redirect};
use super::response::{Expect, Login, check};
use super::settings::{Metadata, SamlSettings};
use super::token::{Grant, ROLES_CLAIM, claim, format_uri, mint, short_format};
use crate::security_fetch::Fetch;
use crate::security_jwt::{Jwt, Key, WallClock};

/// The most responses a node verifies at once; past it the route refuses with 429.
///
/// There is no failure count: a junk post costs one bounded, linear parse, so a count would let
/// any caller lock every SAML login out of the node for no saving.
pub const MAX_BUSY: usize = 8;

/// The claims stock exposes as attributes of a SAML user, as `attr.jwt.<claim>`.
const CLAIMS: [&str; 4] = ["sub", "saml_ni", "saml_nif", "saml_si"];

/// Why an exchange was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// 401 with the challenge; the reason is for the log only.
    Unauthorized(String),
    /// 429: too many verifications in flight.
    Throttled,
    /// 400 with stock's message: the body is not JSON or names no `SAMLResponse`.
    BadRequest(&'static str),
}

/// A user an exchanged token vouches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vouched {
    /// The user.
    pub subject: String,
    /// The backend roles.
    pub roles: Vec<String>,
    /// `attr.jwt.<claim>` for the SAML claims the token carries.
    pub attributes: Vec<(Box<str>, Box<str>)>,
}

/// The SAML domain of one node.
pub struct Saml {
    settings: SamlSettings,
    live: Arc<Live>,
    verifier: Jwt,
    replay: Arc<Mutex<Replay>>,
    /// The token key: the exchange key bound to this IdP, so a token outlives no IdP change.
    key: Vec<u8>,
    fingerprint: String,
    busy: AtomicUsize,
    now: WallClock,
}

struct Busy<'a>(&'a AtomicUsize);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What names the trusted IdP: its entity id and where its metadata comes from. A token is
/// valid only while this stays the same.
#[must_use]
pub fn fingerprint(settings: &SamlSettings) -> String {
    let source = match &settings.metadata {
        Metadata::Url(url) => format!("url {url}"),
        Metadata::Content(_) => "inline".to_owned(),
    };
    // ALLOC: one string a domain build.
    format!(
        "{}\n{}\n{source}",
        settings.idp_entity_id, settings.sp_entity_id
    )
}

impl Saml {
    /// The domain for `settings`; fixed metadata is checked now, URL metadata is fetched by
    /// [`Saml::start`].
    ///
    /// # Errors
    ///
    /// Fixed metadata that does not describe the IdP.
    pub fn new(settings: SamlSettings, fetch: Fetch, now: WallClock) -> Result<Arc<Self>, String> {
        Self::after(settings, fetch, now, None)
    }

    /// [`Saml::new`] that keeps the assertions `before` took, so a rebuild does not let an
    /// exchanged assertion be exchanged again.
    ///
    /// # Errors
    ///
    /// Fixed metadata that does not describe the IdP.
    pub fn after(
        settings: SamlSettings,
        fetch: Fetch,
        now: WallClock,
        before: Option<&Self>,
    ) -> Result<Arc<Self>, String> {
        let live = match &settings.metadata {
            Metadata::Url(url) => {
                Live::fetched(url, &settings.idp_entity_id, fetch, Arc::clone(&now))
            }
            Metadata::Content(xml) => Live::fixed(xml, &settings.idp_entity_id, Arc::clone(&now))?,
        };
        let rules = Rules {
            roles_key: settings.roles_key.as_ref().map(|_| ROLES_CLAIM.to_owned()),
            ..Rules::default()
        };
        let fingerprint = fingerprint(&settings);
        let key = super::token::domain_key(&settings.key, &fingerprint);
        let verifier = Jwt::new(Key::Secret(key.clone()), rules, Arc::clone(&now));
        Ok(Arc::new(Self {
            settings,
            live,
            verifier,
            replay: before.map_or_else(Arc::default, |b| Arc::clone(&b.replay)),
            key,
            fingerprint,
            busy: AtomicUsize::new(0),
            now,
        }))
    }

    /// Starts fetching URL metadata in the background.
    pub fn start(self: &Arc<Self>) {
        self.live.spawn();
    }

    /// What names this domain's IdP; see [`fingerprint`].
    #[must_use]
    pub fn idp(&self) -> &str {
        &self.fingerprint
    }

    /// The metadata held, for status.
    #[must_use]
    pub fn live(&self) -> &Live {
        &self.live
    }

    fn sp(&self) -> (String, String) {
        let acs = acs_url(&self.settings.dashboards_url, None).unwrap_or_default();
        (self.settings.sp_entity_id.clone(), acs)
    }

    /// The `WWW-Authenticate` value of a 401: a fresh `AuthnRequest` to the IdP. `None` before
    /// the metadata is held.
    #[must_use]
    pub fn challenge(&self) -> Option<String> {
        let idp = self.live.current()?;
        let (entity_id, acs) = self.sp();
        let id = new_id().ok()?;
        let force = self.settings.force_authn.unwrap_or(idp.slo.is_none());
        let now = i64::try_from((self.now)()).unwrap_or(i64::MAX);
        let xml = authn_request(
            &Sp {
                entity_id: &entity_id,
                acs: &acs,
            },
            &idp.sso,
            &id,
            now,
            force,
        );
        Some(challenge(&redirect(&idp.sso, &xml).ok()?, &id))
    }

    /// Exchanges a posted `SAMLResponse` for the answer body `{"authorization":"bearer …"}`.
    ///
    /// # Errors
    ///
    /// [`Refused`].
    pub fn exchange(&self, body: &[u8]) -> Result<String, Refused> {
        let now = (self.now)();
        if self.busy.fetch_add(1, Ordering::SeqCst) >= MAX_BUSY {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            return Err(Refused::Throttled);
        }
        let busy = Busy(&self.busy);
        let result = self.login(body, now);
        drop(busy);
        result.map_err(|bad| match bad {
            Bad::Json => Refused::BadRequest("JSON could not be parsed"),
            Bad::Missing => Refused::BadRequest("SAMLResponse is missing from request"),
            Bad::Invalid(why) => Refused::Unauthorized(why),
        })
    }

    fn login(&self, body: &[u8], now: u64) -> Result<String, Bad> {
        let posted = posted(body)?;
        self.checked(&posted, now).map_err(Bad::Invalid)
    }

    fn checked(&self, posted: &super::exchange::Posted, now: u64) -> Result<String, String> {
        let idp = self
            .live
            .current()
            .ok_or_else(|| "the IdP metadata is not held yet".to_owned())?;
        let acs = acs_url(
            &self.settings.dashboards_url,
            posted.acs_endpoint.as_deref(),
        )?;
        let at = i64::try_from(now).unwrap_or(i64::MAX);
        let expect = Expect {
            idp: &self.settings.idp_entity_id,
            sp: &self.settings.sp_entity_id,
            acs: &acs,
            request_id: posted.request_id.as_deref(),
            now: at,
        };
        let login = check(&posted.response, &idp.keys, &expect)?;
        let grant = self.grant(&login, now)?;
        let first = self
            .replay
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .first_use(&login.assertion_id, login.usable_until, at);
        if !first {
            return Err(format!(
                "the assertion [{}] was already exchanged",
                login.assertion_id
            ));
        }
        let token = mint(&self.key, &grant);
        // ALLOC: one answer, bounded by the token.
        let mut out = String::from("{\"authorization\":\"bearer ");
        out.push_str(&token);
        out.push_str("\"}");
        Ok(out)
    }

    fn grant(&self, login: &Login, now: u64) -> Result<Grant, String> {
        let subject = match &self.settings.subject_key {
            None => login.name_id.clone(),
            Some(key) => login.attribute(key).and_then(|v| v.first().cloned()),
        }
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "the response names no subject".to_owned())?;
        let roles = self.settings.roles_key.as_ref().and_then(|key| {
            let values = login.attribute(key).filter(|v| !v.is_empty())?;
            Some(match &self.settings.roles_separator {
                None => values.to_vec(),
                Some(sep) => values
                    .iter()
                    .flat_map(|v| sep.split(v))
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned)
                    .collect(),
            })
        });
        let session = login.session_end.map(|s| u64::try_from(s).unwrap_or(0));
        Ok(Grant {
            subject,
            name_id: self
                .settings
                .subject_key
                .as_ref()
                .and(login.name_id.clone()),
            name_id_format: login
                .name_id_format
                .as_deref()
                .map(|f| short_format(f).to_owned()),
            session_index: login.session_index.clone(),
            roles,
            not_before: now,
            expires: self.settings.expiry.at(now, session)?,
        })
    }

    /// The user an exchanged token vouches for, if its signature and times hold.
    #[must_use]
    pub fn verify(&self, token: &str) -> Option<Vouched> {
        let claims = self.verifier.verify(token)?;
        let attributes = CLAIMS
            .iter()
            .filter_map(|c| claim(token, c).map(|v| (format!("attr.jwt.{c}").into(), v.into())))
            .collect();
        Some(Vouched {
            subject: claims.subject,
            roles: claims.roles,
            attributes,
        })
    }

    /// The IdP logout URL for a user `attribute` describes, as stock's `buildLogoutUrl`; `None`
    /// when the IdP has no logout endpoint or the user no SAML claims.
    #[must_use]
    pub fn logout_url(&self, attribute: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let idp = self.live.current()?;
        let slo = idp.slo.as_deref()?;
        let name_claim = if self.settings.subject_key.is_some() {
            "saml_ni"
        } else {
            "sub"
        };
        let name_id = attribute(&format!("attr.jwt.{name_claim}"))?;
        let format = attribute("attr.jwt.saml_nif").map(|f| format_uri(&f).to_owned());
        let session_index = attribute("attr.jwt.saml_si");
        let (entity_id, acs) = self.sp();
        let now = i64::try_from((self.now)()).unwrap_or(i64::MAX);
        let who = Logout {
            name_id: &name_id,
            format: format.as_deref(),
            session_index: session_index.as_deref(),
        };
        let xml = logout_request(
            &Sp {
                entity_id: &entity_id,
                acs: &acs,
            },
            slo,
            &new_id().ok()?,
            now,
            &who,
        );
        redirect(slo, &xml).ok()
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
