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

/// The Dashboards sign-in flow this node supports; bearer verification does
/// not implement a browser OIDC/SAML redirect flow.
const SIGN_IN: &str = r#""sign_in_options":["BASIC"]"#;

/// The `dashboardsinfo` answer for `name`.
fn info(name: &str, view: Option<crate::security_tenant::View>) -> String {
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
         \"opensearch_dashboards_server_user\":\"kibanaserver\",{tenancy},{SIGN_IN},\
         \"password_validation_error_message\":{message_json},\
         \"password_validation_regex\":{regex},\
         \"resource_sharing_enabled\":false,\"api_tokens_enabled\":false,\
         \"max_duration_seconds\":0}}"
    )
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
                    info(who.name, view.state.as_ref().map(|s| s.tenancy())).as_bytes(),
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
                "{{{},{SIGN_IN}}}",
                tenancy(read.state.as_ref().map(|s| s.tenancy()))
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
            Err(refuse(
                501,
                "not_implemented",
                "multi-tenancy is set with serverless.security.multitenancy.enabled and .private_tenant_enabled through PUT /_cluster/settings; this route does not store them",
            ))
        },
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn identity_and_password_pattern_are_encoded_as_json_strings() {
        let rendered = super::info("a\"\\\n", None);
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
