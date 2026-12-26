//! Tests of the fallback route; compiled only under `#[cfg(test)]`.

use super::super::*;

fn ok(_: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), RestError> {
    Ok(())
}

fn fallback(_: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), RestError> {
    Ok(())
}

fn found(r: &Router, method: Method, path: &str) -> Option<&'static str> {
    let mut bound = Vec::new();
    match r.resolve(Some(method), path, &mut bound) {
        Resolved::Found(route) => Some(route.pattern()),
        _ => None,
    }
}

#[test]
fn without_a_fallback_an_unmatched_path_is_not_found() {
    let r = Router::new()
        .route(Method::Get, "/_cluster/health", &[], ok)
        .expect("routes register");
    let mut bound = Vec::new();
    assert!(matches!(
        r.resolve(Some(Method::Get), "/rig-a/_search", &mut bound),
        Resolved::NotFound
    ));
    assert!(matches!(
        r.resolve(Some(Method::Put), "/_cluster/health", &mut bound),
        Resolved::OtherMethods(_)
    ));
}

#[test]
fn a_fallback_takes_every_path_and_method_no_route_has() {
    let r = Router::new()
        .route(Method::Get, "/_cluster/health", &[], ok)
        .and_then(|r| r.prefix("/_plugins/_x", ok))
        .expect("routes register")
        .with_fallback(fallback);
    assert_eq!(
        found(&r, Method::Get, "/_cluster/health"),
        Some("/_cluster/health")
    );
    assert_eq!(
        found(&r, Method::Get, "/_plugins/_x/y"),
        Some("/_plugins/_x")
    );
    assert_eq!(
        found(&r, Method::Get, "/rig-a/_search"),
        Some(FALLBACK_PATTERN)
    );
    assert_eq!(
        found(&r, Method::Put, "/_cluster/health"),
        Some(FALLBACK_PATTERN)
    );
    assert_eq!(found(&r, Method::Delete, "/"), Some(FALLBACK_PATTERN));
    let deep = format!("/{}", ["a"; MAX_SEGMENTS + 4].join("/"));
    assert_eq!(found(&r, Method::Get, &deep), Some(FALLBACK_PATTERN));
    let mut bound = Vec::new();
    let Resolved::Found(route) = r.resolve(Some(Method::Get), "/x", &mut bound) else {
        panic!("fallback");
    };
    assert!(route.is_prefix(), "a fallback takes any query parameter");
    assert!(bound.is_empty());
}

#[test]
fn a_gated_off_fallback_is_absent() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate = Arc::new(AtomicBool::new(false));
    let r = Router::new()
        .gated(Some(Arc::clone(&gate)))
        .with_fallback(fallback);
    assert_eq!(found(&r, Method::Get, "/x"), None);
    gate.store(true, Ordering::Relaxed);
    assert_eq!(found(&r, Method::Get, "/x"), Some(FALLBACK_PATTERN));
}
