//! `Authorization: Negotiate`: a Kerberos ticket checked by the node's acceptor, its principal
//! the user ([ADR 0192](../../../../docs/adr/0192-kerberos-by-a-native-ticket-acceptor.md)).

use std::sync::Arc;

use oss_coordinator::security::DomainKind;
use oss_rest::Identity;

use super::{Authenticator, Refusal};
use crate::security_kerberos::{Acceptor, Check};
use crate::security_runtime::SecurityRuntime;

/// The acceptor and the settings it reads at each login.
pub(crate) type Kerberos = (Arc<Acceptor>, Arc<SecurityRuntime>);

/// The backend role a Kerberos user holds, `kerberos:<user>`, which role mappings name: a
/// mapping's `users` list never applies to an identity another system vouched for (ADR 0091).
#[must_use]
pub fn backend_role(user: &str) -> String {
    // ALLOC: one role a login.
    format!("kerberos:{user}")
}

impl Authenticator {
    /// Takes `Authorization: Negotiate` tokens with `acceptor`, for the principals and skew that
    /// `runtime`'s settings name.
    #[must_use]
    pub fn with_kerberos(mut self, acceptor: Arc<Acceptor>, runtime: Arc<SecurityRuntime>) -> Self {
        self.kerberos = Some((acceptor, runtime));
        self
    }

    /// Whether a stored, enabled Kerberos domain is the first challenging domain by `order`,
    /// with an acceptor and its principals set: the challenge is then `Negotiate`, as stock
    /// sends its first challenging domain's.
    pub(crate) fn negotiates(&self) -> bool {
        let Some((_, runtime)) = &self.kerberos else {
            return false;
        };
        if runtime.current().kerberos_principals.is_empty() {
            return false;
        }
        let Ok(config) = self.state.config() else {
            return false;
        };
        let stored = config.stored();
        let Some(kerberos) = stored.kerberos().filter(|d| d.challenge) else {
            return false;
        };
        !stored.domains().iter().any(|d| {
            d.kind != DomainKind::Kerberos
                && d.http_enabled
                && d.challenge
                && d.order < kerberos.order
        })
    }

    /// Admits the base64 `token` of a Negotiate header, or says why not. Checks share the
    /// slots password checks run in; a refusal costs two AES decryptions at most.
    pub(crate) fn admit_negotiate(&self, token: &str) -> Result<Arc<Identity>, Refusal> {
        let (acceptor, runtime) = self.kerberos.as_ref().ok_or(Refusal::Unauthorized)?;
        let held = runtime.current();
        if held.kerberos_principals.is_empty() {
            return Err(Refusal::Unauthorized);
        }
        let config = self.state.config().map_err(|_| Refusal::Unavailable)?;
        let slot = self.slot().ok_or(Refusal::Throttled)?;
        let now = i64::try_from((self.clock)() / 1000).unwrap_or(i64::MAX);
        let accepted = acceptor.accept(
            token,
            Check {
                principals: &held.kerberos_principals,
                skew: held.kerberos_skew_secs,
                now,
            },
        );
        drop(slot);
        let accepted = accepted.map_err(|_| Refusal::Unauthorized)?;
        let stored = config.stored();
        let user = accepted.user(stored.kerberos().is_none_or(|d| d.strip_realm));
        if !stored.allows(DomainKind::Kerberos, Some(&user)) {
            return Err(Refusal::Unauthorized);
        }
        // A name a stored user or the administrator holds is never claimed by Kerberos, as by
        // the directory.
        if config.is_admin(user.as_str())
            || config
                .user_checked(&user)
                .map_err(super::refusal_of)?
                .is_some()
        {
            return Err(Refusal::Unauthorized);
        }
        let role = backend_role(&user);
        let identity = Identity::token(Arc::from(user.as_str()), vec![role]);
        Ok(self.with_roles_of(crate::security_ldap_authz::Kind::Kerberos, &user, identity))
    }
}
