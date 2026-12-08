//! `GET|POST /_plugins/_security/dashboardsinfo` and the tenancy config routes:
//! what Dashboards asks at login to learn who the caller is and whether
//! multi-tenancy is on (docs/specs/security-dashboards/SPEC.md).
//!
//! Multi-tenancy is off on this node, the answer `securityconfig` already
//! gives, so these routes tell Dashboards so and refuse a change. Fields and
//! methods are ported from Security 3.10.0.0's DashboardsInfoAction and
//! MultiTenancyConfigApiAction at 45ba0787d56b0958c6ab39c984ed83f8ec064c8a.
//! Capability values describe this node, not stock's stronger password policy
//! or unsupported token/resource-sharing features.

use std::sync::Arc;

use oss_coordinator::security::{MIN_PASSWORD_CHARS, Who};
use oss_doc::mapping::json::write_str;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use crate::route_util::refuse;

/// The tenancy settings as the node has them (the cluster register's
/// `serverless.security.multitenancy.*`), with no default or preferred tenant.
fn tenancy(view: Option<crate::security_tenant::View>) -> String {
    let on = view.is_some_and(|v| v.enabled);
    let private = on && view.is_some_and(|v| v.private);
    format!(
        r#""multitenancy_enabled":{on},"private_tenant_enabled":{private},"default_tenant":"","preferred_tenants":[]"#
    )
}

/// Whether a SAML domain is in force now.
fn saml_on(service: &SecurityService) -> bool {
    service.saml.as_ref().is_some_and(|s| s.current().is_some())
}

/// The Dashboards sign-in flows this node supports: basic, and SAML when its domain is on
/// (docs/adr/0146). No browser OpenID Connect flow is served.
fn sign_in(saml: bool) -> &'static str {
    if saml {
        r#""sign_in_options":["BASIC","SAML"]"#
    } else {
        r#""sign_in_options":["BASIC"]"#
    }
}

/// The `dashboardsinfo` answer for `name`.
fn info(name: &str, view: Option<crate::security_tenant::View>, saml: bool) -> String {
    // ALLOC: one bounded authenticated name and fixed capability fields.
    let mut user = String::new();
    write_str(&mut user, name);
    // ECMAScript without flags: one surrogate pair is one Rust char; a lone
    // surrogate cannot be a Rust string. The negated class includes newlines.
    let pattern =
        format!(r"^(?:[\uD800-\uDBFF][\uDC00-\uDFFF]|[^\uD800-\uDFFF]){{{MIN_PASSWORD_CHARS},}}$");
    let mut regex = String::new();
    write_str(&mut regex, &pattern);
    let message =
        format!("Password must contain at least {MIN_PASSWORD_CHARS} Unicode characters.");
    let mut message_json = String::new();
    write_str(&mut message_json, &message);
    let tenancy = tenancy(view);
    let mt = view.is_some_and(|v| v.enabled);
    format!(
        "{{\"user_name\":{user},\"not_fail_on_forbidden_enabled\":false,\
         \"opensearch_dashboards_mt_enabled\":{mt},\
         \"opensearch_dashboards_index\":\".kibana\",\
         \"opensearch_dashboards_server_user\":\"kibanaserver\",{tenancy},{},\
         \"password_validation_error_message\":{message_json},\
         \"password_validation_regex\":{regex},\
         \"resource_sharing_enabled\":false,\"api_tokens_enabled\":false,\
         \"max_duration_seconds\":0}}",
        sign_in(saml)
    )
}

/// The cluster settings a tenancy config body sets. `default_tenant` and
/// `preferred_tenants` are accepted only empty, since neither is served.
fn tenancy_changes(body: &[u8]) -> Result<Vec<(&'static str, String)>, oss_rest::RestError> {
    let bad = |m: &str| refuse(400, "illegal_argument_exception", m.to_owned());
    let doc: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| oss_rest::RestError::json_parse(e.to_string()))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| bad("a tenancy config is a JSON object"))?;
    let mut out = Vec::new();
    for (key, value) in obj {
        match key.as_str() {
            "multitenancy_enabled" | "private_tenant_enabled" => {
                let on = value
                    .as_bool()
                    .ok_or_else(|| bad("a tenancy flag is true or false"))?;
                let setting = if key == "multitenancy_enabled" {
                    crate::security_setting::MULTITENANCY_ENABLED.key()
                } else {
                    crate::security_setting::PRIVATE_TENANT_ENABLED.key()
                };
                out.push((setting, on.to_string()));
            }
            "default_tenant" if value.as_str() == Some("") => {}
            "preferred_tenants" if value.as_array().is_some_and(Vec::is_empty) => {}
            "default_tenant" | "preferred_tenants" => {
                return Err(bad(
                    "default_tenant and preferred_tenants are not supported here",
                ));
            }
            other => return Err(bad(&format!("unknown tenancy field [{other}]"))),
        }
    }
    Ok(out)
}

/// These information reads have no update body. At most one pooled chunk is
/// inspected, without retaining or parsing a caller's proposed policy.
fn no_body(req: &mut Request<'_>) -> Result<(), oss_rest::RestError> {
    if req.body().next_chunk()?.is_some() {
        return Err(oss_rest::RestError::illegal_argument(
            "This information endpoint does not accept a request body",
        ));
    }
    Ok(())
}

/// The routes: `dashboardsinfo` for any signed-in caller, and the tenancy
/// config read for administrators.
///
/// # Errors
///
/// A route registered twice.
pub fn dashboards_routes(
    router: Router,
    service: &Arc<SecurityService>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for method in [Method::Get, Method::Post] {
        let view = Arc::clone(service);
        router = router.route(
            method,
            "/_plugins/_security/dashboardsinfo",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                no_body(req)?;
                let who: Who<'_> = super::who_of(req);
                resp.send(
                    200,
                    JSON,
                    info(
                        who.name,
                        view.state.as_ref().map(|s| s.tenancy()),
                        saml_on(&view),
                    )
                    .as_bytes(),
                )
            },
        )?;
    }
    let read = Arc::clone(service);
    let router = router.route(
        Method::Get,
        "/_plugins/_security/api/tenancy/config",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = read.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            no_body(req)?;
            let body = format!(
                "{{{},{}}}",
                tenancy(read.state.as_ref().map(|s| s.tenancy())),
                sign_in(saml_on(&read))
            );
            resp.send(200, JSON, body.as_bytes())
        },
    )?;
    let write = Arc::clone(service);
    router.route(
        Method::Put,
        "/_plugins/_security/api/tenancy/config",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = write.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            let Some(cluster) = &write.cluster else {
                return Err(refuse(
                    501,
                    "not_implemented",
                    "multi-tenancy is set with serverless.security.multitenancy.enabled and .private_tenant_enabled through PUT /_cluster/settings; this node cannot store them here",
                ));
            };
            let body = crate::route_util::read_body(req, 4096, "a tenancy config is at most 4 KiB")?;
            let changes = tenancy_changes(&body)?;
            let pairs: Vec<(&str, Option<&str>)> =
                changes.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
            cluster.set(req, &pairs)?;
            let view = write.state.as_ref().map(|s| s.tenancy());
            let body = format!("{{{},{}}}", tenancy(view), sign_in(saml_on(&write)));
            resp.send(200, JSON, body.as_bytes())
        },
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn identity_and_password_pattern_are_encoded_as_json_strings() {
        let rendered = super::info("a\"\\\n", None, false);
        let got: serde_json::Value = serde_json::from_str(&rendered).expect("json");
        assert_eq!(got["user_name"], "a\"\\\n");
        assert!(
            got["password_validation_regex"]
                .as_str()
                .expect("regex")
                .contains(r"\uD800")
        );
        // Captured normally; --nocapture makes the actual response available to
        // the separate ECMAScript policy check without adding Node to Rust tests.
        eprintln!("dashboards-contract={rendered}");
    }
}
