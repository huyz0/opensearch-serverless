//! `GET /_plugins/_security/api/audit`: the audit log's configuration, and
//! with stored configuration `PUT audit/config` and `PATCH audit`
//! (docs/specs/security-parity/SPEC.md, slice 9).

use std::sync::Arc;

use oss_coordinator::security::{
    Answer, MAX_AUDIT_BYTES, StoredAudit, access_denied, apply_ops, parse_ops,
};
use oss_doc::mapping::json::parse;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::{SecurityService, failure, who_of};
use crate::route_util::{read_body, refuse};
use crate::security_audit::Audit;
use crate::security_state::AUDIT_DOC;

fn ok(message: &str) -> Answer {
    Answer {
        status: 200,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"OK","message":"{message}"}}"#),
    }
}

impl SecurityService {
    /// Whether an audit configuration is stored; until one is, the node's own
    /// settings decide what is recorded and `GET` says so.
    fn has_stored_audit(&self) -> bool {
        self.state
            .as_ref()
            .and_then(|s| s.config().ok())
            .is_some_and(|c| c.audit().is_some())
    }

    fn current_audit(&self) -> Result<StoredAudit, RestError> {
        let unavailable = || {
            refuse(
                503,
                "security_exception",
                "the security configuration is unavailable",
            )
        };
        let state = self.state.as_ref().ok_or_else(unavailable)?;
        let config = state.config().map_err(|_| unavailable())?;
        config
            .audit()
            .cloned()
            .or_else(|| StoredAudit::from_body(b"{}").ok())
            .ok_or_else(unavailable)
    }

    fn store_audit(
        &self,
        audit: &Audit,
        req: &Request<'_>,
        config: &StoredAudit,
    ) -> Result<Answer, RestError> {
        let Some(set) = &self.stored else {
            return Ok(access_denied());
        };
        // ALLOC: one marker buffer a request, buffer_bytes, reserved by the caller.
        let mut marker = vec![0u8; self.buffer_bytes];
        // The change is on record before it can take effect.
        audit.record_config_change(who_of(req).name);
        let put = self
            .not_mirrored()
            .and_then(|()| set.put(AUDIT_DOC, config.to_stored().as_bytes(), false, &mut marker));
        self.changed();
        put.map_err(|e| failure(&e))?;
        Ok(ok("'config' updated."))
    }

    fn put_audit(&self, audit: &Audit, req: &mut Request<'_>) -> Result<Answer, RestError> {
        let body = read_body(
            req,
            MAX_AUDIT_BYTES,
            "an audit configuration is larger than 32 KiB",
        )?;
        req.body().reserve(self.buffer_bytes)?;
        match StoredAudit::from_body(&body) {
            Ok(config) => self.store_audit(audit, req, &config),
            Err(answer) => Ok(answer),
        }
    }

    fn patch_audit(&self, audit: &Audit, req: &mut Request<'_>) -> Result<Answer, RestError> {
        let body = read_body(req, MAX_AUDIT_BYTES, "an audit patch is larger than 32 KiB")?;
        req.body().reserve(self.buffer_bytes)?;
        let ops = match parse_ops(&body) {
            Ok(ops) => ops,
            Err(answer) => return Ok(answer),
        };
        let current = self.current_audit()?;
        let patched = match apply_ops(Some(current.wrapped()), &ops) {
            Ok(Some(doc)) => doc,
            Ok(None) => return Ok(access_denied()),
            Err(answer) => return Ok(answer),
        };
        let Ok(parsed) = parse(patched.to_json().as_bytes()) else {
            return Ok(access_denied());
        };
        match StoredAudit::from_body(parsed.to_json().as_bytes()) {
            Ok(config) if config == current => Ok(ok("No updates required")),
            Ok(config) => self.store_audit(audit, req, &config),
            Err(answer) => Ok(answer),
        }
    }
}

/// The audit routes, for administrators only. Without stored configuration
/// `PUT` and `PATCH` answer the refusal stock gives while its configuration
/// is not open to change; with it they store the configuration, and `GET`
/// answers the plugin's shape.
///
/// # Errors
///
/// A route registered twice.
pub fn audit_routes(
    router: Router,
    service: &Arc<SecurityService>,
    audit: &Arc<Audit>,
) -> Result<Router, RouteError> {
    router.mount_for("security", |router| {
        let (read, log) = (Arc::clone(service), Arc::clone(audit));
        let mut router = router.route(
            Method::Get,
            "/_plugins/_security/api/audit",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = read.admin_only(req)? {
                    return resp.send(refused.status, JSON, refused.body.as_bytes());
                }
                if log.is_stored() && read.has_stored_audit() {
                    let config = read.current_audit()?.render();
                    return resp.send(200, JSON, log.describe_stored(&config).as_bytes());
                }
                resp.send(200, JSON, log.describe().as_bytes())
            },
        )?;
        for (method, path) in [
            (Method::Put, "/_plugins/_security/api/audit/config"),
            (Method::Patch, "/_plugins/_security/api/audit"),
        ] {
            let (service, log) = (Arc::clone(service), Arc::clone(audit));
            router = router.route(
                method,
                path,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    if let Some(refused) = service.admin_only(req)? {
                        return resp.send(refused.status, JSON, refused.body.as_bytes());
                    }
                    let answer = if !log.is_stored() {
                        access_denied()
                    } else if req.method() == Method::Patch {
                        service.patch_audit(&log, req)?
                    } else {
                        service.put_audit(&log, req)?
                    };
                    resp.send(answer.status, JSON, answer.body.as_bytes())
                },
            )?;
        }
        Ok(router)
    })
}
