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
                )
                .map_err(|refusal| match refusal {
                    crate::security_tenant::Refusal::Malformed => Denial {
                        status: 400,
                        content_type: TEXT,
                        body: "Invalid securitytenant header".to_owned(),
                        challenge: None,
                    },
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
                        Denial {
                            status: 403,
                            content_type: TEXT,
                            body: "Forbidden".to_owned(),
                            challenge: None,
                        }
                    }
                    crate::security_tenant::Refusal::Unsupported => {
                        self.audit(
                            req,
                            Category::MissingPrivileges,
                            Some(&identity),
                            Some(501),
                            Some("tenant namespace is not isolated"),
                        );
                        let error = oss_rest::RestError::exception(
                            501,
                            oss_rest::Exception::new(
                                "unsupported_operation_exception",
                                "Named and private tenant namespaces are not isolated",
                            ),
                        );
                        // ALLOC: fixed bounded error body, on refusal only.
                        let mut body = Vec::new();
                        let _ = error.write_body(&mut body);
                        Denial {
                            status: 501,
                            content_type: oss_rest::JSON,
                            body: String::from_utf8_lossy(&body).into_owned(),
                            challenge: None,
                        }
                    }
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
                self.audit(req, Category::FailedLogin, None, Some(denial.status), None);
                Verdict::Deny(denial)
            }
        }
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
