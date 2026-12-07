//! The guard that puts an [`Authenticator`] in front of every route: who a
//! request is, from a certificate a trusted front vouched for, a bearer
//! token or basic credentials, with each admission and refusal audited.

use std::sync::Arc;

use oss_coordinator::security::basic;
use oss_rest::{Admission, Denial, Guard, Identity, Router, TrustedSecret, Verdict};

use crate::security_auth::{Authenticator, Refusal};
use crate::security_setting::Category;

const TEXT: &str = "text/plain; charset=UTF-8";

/// `router` accepting a client-certificate name from a front that holds `secret`; unchanged
/// without one, so the headers are dropped.
#[must_use]
pub fn trust(router: Router, secret: Option<&str>) -> Router {
    match secret {
        Some(secret) => router.with_trusted_subject(TrustedSecret::new(secret)),
        None => router,
    }
}

/// The guard that puts an [`Authenticator`] in front of every route, and the
/// audit log that records its refusals and, when enabled, its admissions.
pub struct AuthGuard(
    pub Arc<Authenticator>,
    pub Option<Arc<crate::security_audit::Audit>>,
);

impl AuthGuard {
    fn audit(
        &self,
        req: &Admission<'_>,
        category: Category,
        identity: Option<&Identity>,
        status: Option<u16>,
        source: Option<&str>,
    ) {
        let Some(audit) = self.1.as_ref().filter(|a| a.enabled(category)) else {
            return;
        };
        // A refused login names the user it tried, never the password.
        let tried = req
            .authorization()
            .and_then(basic)
            .map(|(user, _password)| user);
        let user = identity.map(Identity::name).or(tried.as_deref());
        audit.record(&crate::security_audit::Event {
            category,
            user,
            roles: identity.and_then(Identity::token_roles),
            method: req.method().map_or("?", |m| m.as_str()),
            path: req.path(),
            pattern: None,
            status,
            source,
            remote: req.remote_address().map(|a| a.ip()),
        });
    }
}

impl AuthGuard {
    /// Admits `identity` when the tenant its request names, if any, is one it holds.
    fn with_tenant(&self, req: &Admission<'_>, identity: Arc<Identity>) -> Verdict {
        let checked = self
            .0
            .config()
            .map_err(|r| refused(&self.0, r))
            .and_then(|config| {
                crate::security_tenant::access(
                    &config,
                    crate::security_who::who(&identity),
                    req.tenant(),
                    self.0.tenancy(),
                )
                .map_err(|refusal| {
                    match &refusal {
                        crate::security_tenant::Refusal::Malformed => {}
                        crate::security_tenant::Refusal::Forbidden(tenant) => {
                            // ALLOC: one refusal, once.
                            let note = format!("tenant {tenant}");
                            self.audit(
                                req,
                                Category::MissingPrivileges,
                                Some(&identity),
                                Some(403),
                                Some(&note),
                            );
                        }
                        crate::security_tenant::Refusal::Unsupported => {
                            self.audit(
                                req,
                                Category::MissingPrivileges,
                                Some(&identity),
                                Some(501),
                                Some("tenant namespace is not isolated"),
                            );
                        }
                    }
                    crate::security_tenant::denial(refusal)
                })
            });
        match checked {
            Ok(_) => Verdict::Allow(Some(identity)),
            Err(denial) => Verdict::Deny(denial),
        }
    }
}

impl Guard for AuthGuard {
    fn admit(&self, req: &Admission<'_>) -> Verdict {
        // A name a trusted front vouched for wins over any credentials sent; it is
        // namespaced, so it cannot equal a stored, administrator, directory or token name.
        if let Some(name) = req.subject() {
            let identity = Identity::token(
                Arc::from(format!("cert:{name}")),
                vec![format!("cert:{name}")],
            );
            self.audit(
                req,
                Category::Authenticated,
                Some(&identity),
                None,
                Some("certificate"),
            );
            return self.with_tenant(req, identity);
        }
        match self.0.admit_identity(req.authorization()) {
            Ok(identity) => {
                self.audit(req, Category::Authenticated, Some(&identity), None, None);
                self.with_tenant(req, identity)
            }
            Err(refusal) => {
                let denial = refused(&self.0, refusal);
                let stored = self.1.as_ref().is_some_and(|a| a.is_stored());
                let category = if stored && req.authorization().is_some_and(malformed) {
                    Category::BadHeaders
                } else {
                    Category::FailedLogin
                };
                self.audit(req, category, None, Some(denial.status), None);
                Verdict::Deny(denial)
            }
        }
    }
}

/// Whether an `Authorization` header is not one this server reads: not a
/// basic or bearer scheme, or a basic one whose credentials do not decode.
fn malformed(header: &str) -> bool {
    match header.split_once(' ') {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("bearer") => false,
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("basic") => basic(header).is_none(),
        _ => true,
    }
}

fn refused(auth: &Authenticator, refusal: Refusal) -> Denial {
    match refusal {
        Refusal::Unauthorized => Denial {
            status: 401,
            content_type: TEXT,
            body: "Unauthorized".to_owned(),
            challenge: Some(if auth.has_jwt() {
                "Basic realm=\"OpenSearch Security\", Bearer"
            } else {
                "Basic realm=\"OpenSearch Security\""
            }),
        },
        Refusal::Throttled => Denial {
            status: 429,
            content_type: TEXT,
            body: "Too many authentication attempts".to_owned(),
            challenge: None,
        },
        Refusal::Unavailable => Denial {
            status: 503,
            content_type: TEXT,
            body: "The security configuration is unavailable".to_owned(),
            challenge: None,
        },
    }
}
