//! The route table of the store: each path under `/_ltr` and under
//! `/_plugins/_ltr`, with and without a store name.

use std::sync::Arc;

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use super::{LtrService, Object};

/// The query parameters a store request accepts: the plugin's own, and the
/// timeouts every admin route takes.
const PARAMS: &[&str] = &[
    "prefix",
    "from",
    "size",
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
];

type Handler = fn(&LtrService, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>;

/// `(methods, path under the root, handler)`; `{store}` paths come twice.
fn table() -> Vec<(&'static [Method], &'static str, Handler)> {
    use Method::{Delete, Get, Post, Put};
    vec![
        (&[Put, Post], "", LtrService::create_store),
        (&[Delete], "", LtrService::delete_store),
        (&[Get], "", LtrService::list_stores),
        (
            &[Put, Post],
            "/_featureset/{name}",
            LtrService::put_featureset,
        ),
        (&[Get], "/_featureset/{name}", |s, q, r| {
            s.get(Object::FeatureSet, q, r)
        }),
        (&[Delete], "/_featureset/{name}", |s, q, r| {
            s.delete(Object::FeatureSet, q, r)
        }),
        (&[Get], "/_featureset", |s, q, r| {
            s.page(Object::FeatureSet, q, r)
        }),
        (
            &[Post],
            "/_featureset/{name}/_addfeatures",
            LtrService::add_features,
        ),
        (&[Post], "/_featureset/{name}/_createmodel", |s, q, r| {
            s.put_model(true, q, r)
        }),
        (&[Put, Post], "/_model/{name}", |s, q, r| {
            s.put_model(false, q, r)
        }),
        (&[Get], "/_model/{name}", |s, q, r| {
            s.get(Object::Model, q, r)
        }),
        (&[Delete], "/_model/{name}", |s, q, r| {
            s.delete(Object::Model, q, r)
        }),
        (&[Get], "/_model", |s, q, r| s.page(Object::Model, q, r)),
        (&[Put, Post], "/_feature/{name}", LtrService::put_feature),
        (&[Get], "/_feature/{name}", |s, q, r| {
            s.get(Object::Feature, q, r)
        }),
        (&[Delete], "/_feature/{name}", |s, q, r| {
            s.delete(Object::Feature, q, r)
        }),
        (&[Get], "/_feature", |s, q, r| s.page(Object::Feature, q, r)),
        (&[Post], "/_clearcache", LtrService::clear_cache),
    ]
}

/// The store routes.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<LtrService>) -> Result<Router, RouteError> {
    router.mount_for("ltr", |mut router| {
        for root in ["/_ltr", "/_plugins/_ltr", "/_opendistro/_ltr"] {
            for (methods, tail, handler) in table() {
                let paths = if tail.is_empty() {
                    // The store routes: `/_ltr` and `/_ltr/{store}`.
                    vec![root.to_owned(), format!("{root}/{{store}}")]
                } else {
                    vec![format!("{root}{tail}"), format!("{root}/{{store}}{tail}")]
                };
                for path in paths {
                    // The router keeps its patterns for the life of the process: a
                    // handful of startup strings, leaked once.
                    let path: &'static str = Box::leak(path.into_boxed_str());
                    for &method in methods {
                        let service = Arc::clone(service);
                        router = router.route(
                            method,
                            path,
                            PARAMS,
                            move |q: &mut Request<'_>, r: &mut Response<'_>| {
                                handler(&service, q, r)
                            },
                        )?;
                    }
                }
            }
        }
        for root in ["/_ltr", "/_plugins/_ltr", "/_opendistro/_ltr"] {
            for tail in [
                "/_featureset/{name}/_addfeatures/{query}",
                "/{store}/_featureset/{name}/_addfeatures/{query}",
            ] {
                // ALLOC: the router keeps its patterns for the life of the process.
                let path: &'static str = Box::leak(format!("{root}{tail}").into_boxed_str());
                let service = Arc::clone(service);
                router = router.route(
                    Method::Post,
                    path,
                    super::add_stored::PARAMS,
                    move |q: &mut Request<'_>, r: &mut Response<'_>| {
                        LtrService::add_stored_features(&service, q, r)
                    },
                )?;
            }
        }
        for root in ["/_ltr", "/_plugins/_ltr", "/_opendistro/_ltr"] {
            for tail in ["/_stats", "/_stats/{stat}"] {
                // ALLOC: the router keeps its patterns for the life of the process.
                let path: &'static str = Box::leak(format!("{root}{tail}").into_boxed_str());
                let service = Arc::clone(service);
                router = router.route(
                    Method::Get,
                    path,
                    PARAMS,
                    move |q: &mut Request<'_>, r: &mut Response<'_>| {
                        LtrService::stats(&service, q, r)
                    },
                )?;
            }
        }
        router = router.route(Method::Get, "/_ltr/_cachestats", PARAMS, {
            let service = Arc::clone(service);
            move |q: &mut Request<'_>, r: &mut Response<'_>| service.cache_stats(q, r)
        })?;
        // The stock plugin's stats: `/_plugins/_ltr[/{node}]/stats[/{stat}]`.
        for path in [
            "/_plugins/_ltr/stats",
            "/_plugins/_ltr/stats/{stat}",
            "/_plugins/_ltr/{node}/stats",
            "/_plugins/_ltr/{node}/stats/{stat}",
        ] {
            let service = Arc::clone(service);
            router = router.route(
                Method::Get,
                path,
                PARAMS,
                move |q: &mut Request<'_>, r: &mut Response<'_>| service.plugin_stats(q, r),
            )?;
        }
        Ok(router)
    })
}
