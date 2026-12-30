//! The guard that puts an [`Authenticator`] in front of every route: who a
//! request is, from a certificate a trusted front vouched for, a bearer
//! token or basic credentials, with each admission and refusal audited.

use std::sync::Arc;

use oss_coordinator::security::basic;
use oss_rest::{Admission, Denial, Guard, Identity, Router, TrustedSecret, Verdict};

use crate::security_auth::{Authenticator, Refusal};
use crate::security_proxy::Outcome;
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
            remote: match identity.and_then(Identity::forwarded_for) {
                Some(forwarded) => forwarded,
                None => req.remote_address(),
            }
            .map(|a| a.ip()),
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
        // Under the stock cluster's mirror only its internal users and the static
        // administrator sign in: this node's own domains are not the stock cluster's.
        if self.0.mirrored() {
            return match self.0.admit_internal(req.authorization()) {
                Ok(identity) => {
                    self.audit(req, Category::Authenticated, Some(&identity), None, None);
                    self.with_tenant(req, identity)
                }
                Err(refusal) => {
                    let denial = refused(&self.0, refusal);
                    self.audit(req, Category::FailedLogin, None, Some(denial.status), None);
                    Verdict::Deny(denial)
                }
            };
        }
        // The SAML exchange is open: its caller has no credentials yet (docs/adr/0146).
        if req.authorization().is_none()
            && crate::security_saml::exchange::is_exchange(req.method(), req.path())
            && self.0.saml.as_ref().is_some_and(|s| s.current().is_some())
        {
            let name = crate::security_saml::exchange::EXCHANGE_CALLER;
            return Verdict::Allow(Some(Identity::token(Arc::from(name), Vec::new())));
        }
        let mut listed = false;
        if let Some(domain) = self.0.proxy() {
            listed = domain.lists(req.subject(), req.subject_is_dn());
            match domain.claim(req, &|| self.0.config()) {
                Outcome::Admit(identity) => {
                    let name = identity.name().to_owned();
                    let identity = self.0.with_roles_of(
                        crate::security_ldap_authz::Kind::Proxy,
                        &name,
                        identity,
                    );
                    self.audit(
                        req,
                        Category::Authenticated,
                        Some(&identity),
                        None,
                        Some("proxy"),
                    );
                    return self.with_tenant(req, identity);
                }
                Outcome::Refuse(refusal, note) => {
                    let denial = refused(&self.0, refusal);
                    self.audit(
                        req,
                        Category::FailedLogin,
                        None,
                        Some(denial.status),
                        Some(note),
                    );
                    return Verdict::Deny(denial);
                }
                Outcome::NoUser | Outcome::NotProxy => {}
            }
        }
        // A name a trusted front vouched for wins over any credentials sent; it is
        // namespaced, so it cannot equal a stored, administrator, directory or token name.
        // A listed proxy's own name is never an identity.
        // A whole DN has a prefix of its own, so no attribute value (which may hold `=` and
        // `,`) can stand for it (ADR 0144).
        if let Some(name) = req.subject().filter(|_| !listed) {
            let (prefix, kind) = if req.subject_is_dn() {
                ("certdn", crate::security_ldap_authz::Kind::CertDn)
            } else {
                ("cert", crate::security_ldap_authz::Kind::Cert)
            };
            let identity = Identity::token(
                Arc::from(format!("{prefix}:{name}")),
                vec![format!("{prefix}:{name}")],
            );
            let identity = self.0.with_roles_of(kind, name, identity);
            self.audit(
                req,
                Category::Authenticated,
                Some(&identity),
                None,
                Some("certificate"),
            );
            return self.with_tenant(req, identity);
        }
        let token_header = match self.0.jwt_header().map(|h| req.header(h)) {
            Some((_, true)) => {
                let denial = refused(&self.0, Refusal::Unauthorized);
                self.audit(
                    req,
                    Category::FailedLogin,
                    None,
                    Some(401),
                    Some("repeated token header"),
                );
                return Verdict::Deny(denial);
            }
            Some((value, false)) => Some(value),
            None => None,
        };
        let sent = token_header.flatten().is_some() || req.url_token().is_some();
        if self.0.anonymous() && !sent && wants_anonymous(req) {
            return self.anonymous(req);
        }
        match self
            .0
            .admit_request(req.authorization(), token_header, req.url_token())
        {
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

impl AuthGuard {
    /// Admits `req` as the anonymous user, or refuses it over gRPC as stock does.
    fn anonymous(&self, req: &Admission<'_>) -> Verdict {
        if req.transport() == Some(oss_rest::Transport::Grpc) {
            let denial = Denial {
                status: 400,
                content_type: TEXT,
                body: "Anonymous auth not supported over gRPC".to_owned(),
                challenge: None,
            };
            self.audit(
                req,
                Category::FailedLogin,
                None,
                Some(400),
                Some("anonymous"),
            );
            return Verdict::Deny(denial);
        }
        let identity = Identity::token(
            Arc::from(ANONYMOUS_USER),
            vec![ANONYMOUS_BACKEND_ROLE.to_owned()],
        );
        self.audit(
            req,
            Category::Authenticated,
            Some(&identity),
            None,
            Some("anonymous"),
        );
        self.with_tenant(req, identity)
    }
}

/// The user an anonymous request acts as, as on stock.
pub const ANONYMOUS_USER: &str = "opendistro_security_anonymous";
/// The backend role the anonymous user holds, as on stock.
pub const ANONYMOUS_BACKEND_ROLE: &str = "opendistro_security_anonymous_backendrole";

/// Whether `req` asks for anonymous login: it sends no `Authorization` header and either no
/// `auth_type` or `auth_type=anonymous` (stock's `isRequestForAnonymousLogin`). Credentials sent
/// are always checked, so anonymous login is never a way around a wrong password.
fn wants_anonymous(req: &Admission<'_>) -> bool {
    req.authorization().is_none()
        && req
            .query_param("auth_type")
            .is_none_or(|kind| kind == "anonymous")
}

/// Whether an `Authorization` header is not one this server reads: not a
/// basic or bearer scheme, or a basic one whose credentials do not decode.
fn malformed(header: &str) -> bool {
    match header.split_once(' ') {
        Some((scheme, _))
            if scheme.eq_ignore_ascii_case("bearer")
                || scheme.eq_ignore_ascii_case("negotiate") =>
        {
            false
        }
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("basic") => basic(header).is_none(),
        _ => true,
    }
}

/// Stock's body beside a `Negotiate` challenge.
const NEGOTIATE_BODY: &str = r#"{"error":{"header":{"WWW-Authenticate":"Negotiate"}}}"#;

fn refused(auth: &Authenticator, refusal: Refusal) -> Denial {
    match refusal {
        // A challenging Kerberos domain asks as stock's does: `Negotiate`, with its JSON body.
        Refusal::Unauthorized if auth.negotiates() => Denial {
            status: 401,
            content_type: oss_rest::JSON,
            body: NEGOTIATE_BODY.to_owned(),
            challenge: Some("Negotiate".into()),
        },
        Refusal::Unauthorized => Denial {
            status: 401,
            content_type: TEXT,
            body: "Unauthorized".to_owned(),
            // With SAML on, its IdP challenge alone, as stock sends its one challenging domain's.
            challenge: Some(
                match auth
                    .saml
                    .as_ref()
                    .and_then(|s| s.current())
                    .and_then(|s| s.challenge())
                {
                    Some(idp) => idp.into(),
                    None if auth.has_jwt() => "Basic realm=\"OpenSearch Security\", Bearer".into(),
                    None => "Basic realm=\"OpenSearch Security\"".into(),
                },
            ),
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
