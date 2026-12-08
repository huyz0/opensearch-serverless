//! `PUT api/ssl/{certType}/reloadcerts`
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)): reloads
//! this node's edge certificates from their files, when the persisted cluster setting
//! `plugins.security.ssl_cert_reload_enabled` is on, for a caller whose roles grant
//! `restapi:admin/ssl/certs/reload` under `plugins.security.restapi.admin.enabled`. Every attempt
//! past the access check, the setting and the type check is audited.

use std::sync::Arc;

use oss_coordinator::security::Answer;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use super::authinfo::who_of;
use super::certs::ssl_access;
use crate::security_audit::{Audit, Reload};
use crate::security_certs::{Certificates, Leaf, Reloaded};
use crate::security_state::SecurityState;

/// The action a role grants to reload the certificates.
pub const CERTS_RELOAD_ACTION: &str = "restapi:admin/ssl/certs/reload";

/// Stock's `{"status":<name>,"message":<message>}`.
fn status(code: u16, name: &str, message: &str) -> Answer {
    // ALLOC: one short answer.
    let mut body = String::from(r#"{"status":"#);
    oss_doc::mapping::json::write_str(&mut body, name);
    body.push_str(r#","message":"#);
    oss_doc::mapping::json::write_str(&mut body, message);
    body.push('}');
    Answer { status: code, body }
}

fn pair(leaf: Option<&(String, String)>) -> Option<(&str, &str)> {
    leaf.map(|(s, n)| (s.as_str(), n.as_str()))
}

/// Reloads `cert_type` and answers as stock, auditing the attempt for `user`.
fn reload(
    certs: &Certificates,
    audit: &Audit,
    (user, node): (&str, &str),
    cert_type: &str,
    same_names: bool,
) -> Answer {
    let (old, new, outcome, answer): (Leaf, Leaf, String, Answer) = match cert_type {
        "transport" => {
            let why = "SSL for transport is disabled";
            (None, None, why.into(), status(400, "BAD_REQUEST", why))
        }
        _ => match certs.reload_http(same_names) {
            Reloaded::NoTls => {
                let why = "SSL for HTTP is disabled";
                (None, None, why.into(), status(400, "BAD_REQUEST", why))
            }
            Reloaded::Unchanged(old) => (old, None, "unchanged".into(), updated()),
            Reloaded::Updated { old, new } => (old, new, "updated".into(), updated()),
            Reloaded::Refused(old, why) => {
                let answer = status(500, "INTERNAL_SERVER_ERROR", &why);
                (old, None, why, answer)
            }
        },
    };
    audit.record_cert_reload(&Reload {
        user,
        node,
        old: pair(old.as_ref()),
        new: pair(new.as_ref()),
        outcome: &outcome,
    });
    answer
}

fn updated() -> Answer {
    Answer {
        status: 200,
        // ALLOC: a fixed body.
        body: r#"{"message":"updated http certs"}"#.to_owned(),
    }
}

/// Registers the reload route over `certs`, auditing to `audit`.
///
/// # Errors
///
/// A route registered twice.
pub fn reload_routes(
    router: Router,
    service: &Arc<SecurityService>,
    state: &Arc<SecurityState>,
    (certs, audit): (&Arc<Certificates>, &Arc<Audit>),
) -> Result<Router, RouteError> {
    let (service, state) = (Arc::clone(service), Arc::clone(state));
    let (certs, audit) = (Arc::clone(certs), Arc::clone(audit));
    router.mount_for("security", |router| {
        router.route(
            Method::Put,
            "/_plugins/_security/api/ssl/{certType}/reloadcerts",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let answer = match ssl_access(&service, &state, req, CERTS_RELOAD_ACTION)? {
                    Some(refused) => refused,
                    None => {
                        let held = service.settings_held();
                        // ALLOC: one short path segment.
                        let cert_type = req
                            .path_param("certType")
                            .map(|t| t.trim().to_ascii_lowercase())
                            .unwrap_or_default();
                        if !held.cert_reload {
                            status(
                                400,
                                "BAD_REQUEST",
                                &format!(
                                    "no handler found for uri [{}] and method [PUT]. In order to \
                                     use SSL reload functionality set \
                                     plugins.security.ssl_cert_reload_enabled to true",
                                    req.raw_path()
                                ),
                            )
                        } else if cert_type != "http" && cert_type != "transport" {
                            status(
                                403,
                                "FORBIDDEN",
                                "invalid uri path, please use \
                                 /_plugins/_security/api/ssl/http/reload or \
                                 /_plugins/_security/api/ssl/transport/reload",
                            )
                        } else {
                            let who = who_of(req).name;
                            reload(
                                &certs,
                                &audit,
                                (who, certs.node_id()),
                                &cert_type,
                                held.cert_reload_same_names,
                            )
                        }
                    }
                };
                resp.send(answer.status, JSON, answer.body.as_bytes())
            },
        )
    })
}
