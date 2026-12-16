//! `GET api/_upgrade_check` and `POST api/_upgrade_perform`
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).
//!
//! Stock compares the stored `roles` with the plugin's bundled defaults and patches the
//! difference. Here the reserved configuration is code, so there is never a bundled
//! difference: the check says none is available and a perform is stock's "no differences"
//! refusal. The `configs` parameter is checked as stock checks it.

use std::sync::Arc;

use oss_coordinator::security::Answer;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;

/// Stock's configuration types, lowercase, as a parameter names them, beside the uppercase
/// form its refusal prints.
const TYPES: [(&str, &str); 9] = [
    ("actiongroups", "ACTIONGROUPS"),
    ("allowlist", "ALLOWLIST"),
    ("audit", "AUDIT"),
    ("config", "CONFIG"),
    ("internalusers", "INTERNALUSERS"),
    ("nodesdn", "NODESDN"),
    ("roles", "ROLES"),
    ("rolesmapping", "ROLESMAPPING"),
    ("tenants", "TENANTS"),
];

/// What stock does with the `configs` parameter.
#[derive(Debug, PartialEq, Eq)]
enum Configs {
    /// `roles`, named or by default.
    Roles,
    /// Only names stock does not know (each ignored): nothing to compare.
    Nothing,
    /// Known types other than `roles`, as stock's refusal names them.
    Unsupported(String),
}

/// Reads `configs` (comma-separated, case-insensitive) as stock's `CType.fromStringValues`.
fn configs(param: Option<&str>) -> Configs {
    let Some(param) = param else {
        return Configs::Roles;
    };
    let mut roles = false;
    // ALLOC: at most the nine type names, once an administrator request.
    let mut other: Vec<&str> = Vec::new();
    for name in param.split(',') {
        let name = name.trim().to_ascii_lowercase();
        match TYPES.iter().find(|(lc, _)| *lc == name) {
            Some(("roles", _)) => roles = true,
            Some((_, upper)) if !other.contains(upper) => other.push(upper),
            _ => {}
        }
    }
    if !other.is_empty() {
        return Configs::Unsupported(format!("[{}]", other.join(", ")));
    }
    if roles {
        Configs::Roles
    } else {
        Configs::Nothing
    }
}

/// Stock's `{"status":"BAD_REQUEST","message":...}`.
fn bad_request(message: &str) -> Answer {
    // ALLOC: one refusal, a fixed message and at most the nine type names.
    let mut body = String::from(r#"{"status":"BAD_REQUEST","message":"#);
    oss_doc::mapping::json::write_str(&mut body, message);
    body.push('}');
    Answer { status: 400, body }
}

/// The answer to a check (`perform` false) or a perform.
fn answer(perform: bool, param: Option<&str>) -> Answer {
    match (configs(param), perform) {
        (Configs::Unsupported(names), _) => {
            bad_request(&format!("Unsupported configurations for upgrade, {names}"))
        }
        (_, false) => Answer {
            status: 200,
            body: r#"{"status":"OK","upgradeAvailable":false}"#.to_owned(),
        },
        (Configs::Nothing, true) => bad_request("Unable to upgrade, no differences found"),
        (Configs::Roles, true) => {
            bad_request("Unable to upgrade, no differences found in 'roles' config")
        }
    }
}

/// Registers the two routes.
///
/// # Errors
///
/// A route registered twice.
pub fn upgrade_routes(
    router: Router,
    service: &Arc<SecurityService>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for (method, path, perform) in [
        (Method::Get, "/_plugins/_security/api/_upgrade_check", false),
        (
            Method::Post,
            "/_plugins/_security/api/_upgrade_perform",
            true,
        ),
    ] {
        let s = Arc::clone(service);
        router = router.route(
            method,
            path,
            &["configs", "entities"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = s.admin_only(req)? {
                    return resp.send(refused.status, JSON, refused.body.as_bytes());
                }
                let a = answer(perform, req.param("configs").as_deref());
                resp.send(a.status, JSON, a.body.as_bytes())
            },
        )?;
    }
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-parity AC-60
    #[test]
    fn a_check_finds_nothing_and_a_perform_is_stocks_refusal() {
        assert_eq!(
            answer(false, None).body,
            r#"{"status":"OK","upgradeAvailable":false}"#
        );
        assert_eq!(answer(false, None).status, 200);
        let perform = answer(true, None);
        assert_eq!(perform.status, 400);
        assert_eq!(
            perform.body,
            r#"{"status":"BAD_REQUEST","message":"Unable to upgrade, no differences found in 'roles' config"}"#
        );
        assert_eq!(answer(true, Some("Roles")).body, perform.body);
        assert_eq!(
            answer(true, Some("nonsense")).body,
            r#"{"status":"BAD_REQUEST","message":"Unable to upgrade, no differences found"}"#
        );
        assert_eq!(answer(false, Some("nonsense")).status, 200);
    }

    // docs/specs/security-parity AC-60
    #[test]
    fn a_type_other_than_roles_is_unsupported_for_both() {
        for perform in [false, true] {
            let a = answer(perform, Some("roles, config,Config,tenants,x"));
            assert_eq!(a.status, 400);
            assert_eq!(
                a.body,
                r#"{"status":"BAD_REQUEST","message":"Unsupported configurations for upgrade, [CONFIG, TENANTS]"}"#
            );
        }
        assert_eq!(configs(Some("roles")), Configs::Roles);
        assert_eq!(configs(Some("")), Configs::Nothing);
    }
}
