//! Bearer tokens: an API token, an on-behalf-of token or one of the external
//! domain, each throttled by what names it
//! ([ADR 0172](../../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).

use std::sync::Arc;

use oss_rest::Identity;

use oss_coordinator::security::{Claims, DomainKind, admissible};

use super::{Authenticator, FAILURE_WINDOW_MILLIS, MAX_CACHED, MAX_FAILURES, Refusal, lock};

impl Authenticator {
    /// Admits a bearer `token`, or says why not. A throttled bucket refuses
    /// before any signature is checked. API tokens are throttled by their id
    /// and every other token by one shared bucket, so a stranger's bad
    /// tokens cannot lock out the holders of API tokens.
    pub(crate) fn admit_token(&self, token: &str) -> Result<Arc<Identity>, Refusal> {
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
                self.state.deployment(),
            );
        }
        if let Some((obo, runtime)) = &self.obo
            && runtime.current().obo_enabled
            && let Some(identity) = obo.verify(token)
        {
            return Some(identity);
        }
        // An HS512 token is tried against the SAML exchange key first (docs/adr/0146).
        if let Some(saml) = self
            .saml
            .as_ref()
            .filter(|_| crate::security_saml::token::is_hs512(token))
            .and_then(|s| s.current())
            && let Some(v) = saml.verify(token)
        {
            // A stored configuration may switch the SAML domain off, or skip a subject.
            if !config.stored().allows(DomainKind::Saml, Some(&v.subject)) {
                return None;
            }
            let claims = Claims {
                subject: v.subject,
                roles: v.roles,
            };
            return admissible(config, &claims).then(|| {
                Identity::token_with(Arc::from(claims.subject), claims.roles, v.attributes)
            });
        }
        let jwt = self.jwt.as_ref()?;
        let verified = jwt.verify(token);
        // A stored configuration may switch the token domain off, or skip a subject.
        let verified = verified.filter(|c| config.stored().allows(self.jwt_kind, Some(&c.subject)));
        verified
            .filter(|c| admissible(config, c))
            .map(|claims| Identity::token(Arc::from(claims.subject), claims.roles))
    }
}
