//! The route table: each path by GET and POST, under both prefixes.

use std::sync::Arc;

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use super::SqlService;

/// The query parameters a SQL request takes.
const PARAMS: &[&str] = &["format", "sanitize", "pretty", "request_timeout"];

type Handler = fn(&SqlService, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>;

/// Mounts `/_plugins/_sql`, `/_plugins/_ppl`, their `_opendistro` twins and `_explain`.
///
/// # Errors
///
/// A route that cannot be registered.
pub fn routes(router: Router, service: &Arc<SqlService>) -> Result<Router, RouteError> {
    let table: [(&str, Handler); 8] = [
        ("/_plugins/_ppl", SqlService::run_ppl),
        ("/_opendistro/_ppl", SqlService::run_ppl),
        ("/_plugins/_ppl/_explain", SqlService::explain_ppl),
        ("/_opendistro/_ppl/_explain", SqlService::explain_ppl),
        ("/_plugins/_sql", SqlService::run),
        ("/_opendistro/_sql", SqlService::run),
        ("/_plugins/_sql/_explain", SqlService::explain),
        ("/_opendistro/_sql/_explain", SqlService::explain),
    ];
    router.mount_for("sql", |mut router| {
        // A cursor holds nothing on the node, so closing one frees nothing.
        for path in ["/_plugins/_sql/close", "/_opendistro/_sql/close"] {
            let service = Arc::clone(service);
            router = router.route(
                Method::Post,
                path,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.close(req, resp),
            )?;
        }
        for (path, handler) in table {
            for method in [Method::Get, Method::Post] {
                let service = Arc::clone(service);
                router = router.route(
                    method,
                    path,
                    PARAMS,
                    move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                        handler(&service, req, resp)
                    },
                )?;
            }
        }
        for path in ["/_plugins/_sql/stats", "/_opendistro/_sql/stats"] {
            let service = Arc::clone(service);
            router = router.route(
                Method::Get,
                path,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.stats(req, resp),
            )?;
        }
        router.route(Method::Get, "/_plugins/_query/settings", &[], {
            let service = Arc::clone(service);
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.settings(req, resp)
        })
    })
}
