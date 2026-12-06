//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

fn ok(_: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), RestError> {
    Ok(())
}

fn segs(path: &str) -> Vec<&str> {
    split(path).map(|r| &path[r]).collect()
}

#[test]
fn paths_split_like_java() {
    assert_eq!(segs("/"), Vec::<&str>::new());
    assert_eq!(segs(""), Vec::<&str>::new());
    assert_eq!(segs("/_search"), ["_search"]);
    assert_eq!(segs("/_search/"), ["_search"]);
    assert_eq!(segs("/a//b"), ["a", "", "b"]);
    assert_eq!(segs("//a"), ["", "a"]);
    assert_eq!(segs("a/b"), ["a", "b"]);
    assert_eq!(segs("/a/b///"), ["a", "b"]);
}

#[test]
fn a_route_group_restores_its_previous_owner_after_a_nested_mount() {
    let router = Router::new()
        .mount_for("outer", |router| {
            router
                .route(Method::Get, "/before", &[], ok)?
                .mount_for("inner", |router| router.prefix("/nested", ok))?
                .route(Method::Get, "/after", &[], ok)
        })
        .and_then(|router| router.route(Method::Get, "/unowned", &[], ok))
        .expect("routes register");
    let registrations: Vec<_> = router
        .registrations()
        .map(|route| (route.pattern, route.owner, route.method))
        .collect();
    assert_eq!(
        registrations,
        [
            ("/before", Some("outer"), Some(Method::Get)),
            ("/after", Some("outer"), Some(Method::Get)),
            ("/unowned", None, Some(Method::Get)),
            ("/nested", Some("inner"), None),
        ]
    );
}

/// Whether `a` is preferred over `b`: at the first position where one has a
/// literal and the other a parameter, the literal wins.
fn more_explicit(a: &Route, b: &Route) -> bool {
    for (x, y) in a.segments.iter().zip(&b.segments) {
        match (x, y) {
            (Segment::Literal(_), Segment::Param(_)) => return true,
            (Segment::Param(_), Segment::Literal(_)) => return false,
            _ => {}
        }
    }
    false
}

fn matches(route: &Route, path: &str) -> bool {
    let mut segs = split(path);
    for seg in &route.segments {
        let Some(r) = segs.next() else {
            return false;
        };
        if let Segment::Literal(lit) = seg
            && path[r] != **lit
        {
            return false;
        }
    }
    segs.next().is_none()
}

fn router() -> Router {
    Router::new()
        .route(Method::Get, "/_search", &["q"], ok)
        .and_then(|r| r.route(Method::Post, "/_search", &["q"], ok))
        .and_then(|r| r.route(Method::Get, "/{index}/_search", &["q", "size"], ok))
        .and_then(|r| r.route(Method::Get, "/{index}/{type}", &[], ok))
        .and_then(|r| r.route(Method::Get, "/_cat/{what}", &[], ok))
        .and_then(|r| r.route(Method::Put, "/{index}", &[], ok))
        .and_then(|r| r.route(Method::Get, "/", &[], ok))
        .expect("routes register")
}

fn found(r: &Router, m: Method, path: &str) -> Option<(&'static str, Vec<(&'static str, String)>)> {
    let mut bound = Vec::new();
    match r.resolve(Some(m), path, &mut bound) {
        Resolved::Found(route) => Some((
            route.pattern(),
            bound
                .iter()
                .map(|(n, rg)| (*n, path[rg.clone()].to_owned()))
                .collect(),
        )),
        _ => None,
    }
}

#[test]
fn explicit_segments_beat_patterns() {
    let r = router();
    assert_eq!(
        found(&r, Method::Get, "/_search").map(|f| f.0),
        Some("/_search")
    );
    assert_eq!(
        found(&r, Method::Get, "/logs/_search"),
        Some(("/{index}/_search", vec![("index", "logs".to_owned())]))
    );
    assert_eq!(
        found(&r, Method::Get, "/_cat/indices").map(|f| f.0),
        Some("/_cat/{what}")
    );
    assert_eq!(
        found(&r, Method::Get, "/logs/x"),
        Some((
            "/{index}/{type}",
            vec![("index", "logs".to_owned()), ("type", "x".to_owned())]
        ))
    );
    assert_eq!(found(&r, Method::Get, "/").map(|f| f.0), Some("/"));
    assert_eq!(
        found(&r, Method::Get, "/logs/_search/").map(|f| f.0),
        Some("/{index}/_search")
    );
}

#[test]
fn other_methods_and_no_match() {
    let r = router();
    let mut bound = Vec::new();
    // `/{index}` matches `/_search` too, so PUT is allowed, as in Java.
    match r.resolve(Some(Method::Delete), "/_search", &mut bound) {
        Resolved::OtherMethods(m) => assert_eq!(m.to_string(), "[GET, POST, PUT]"),
        _ => panic!("expected other methods"),
    }
    match r.resolve(None, "/_search", &mut bound) {
        Resolved::OtherMethods(m) => assert_eq!(m.to_string(), "[GET, POST, PUT]"),
        _ => panic!("expected other methods"),
    }
    assert!(matches!(
        r.resolve(Some(Method::Get), "/a/b/c/d", &mut bound),
        Resolved::NotFound
    ));
    // `/logs` matches the PUT route only.
    match r.resolve(Some(Method::Get), "/logs", &mut bound) {
        Resolved::OtherMethods(m) => assert_eq!(m.to_string(), "[PUT]"),
        _ => panic!("expected other methods"),
    }
}

#[test]
fn accepted_parameters_include_path_parameters() {
    let r = router();
    let mut bound = Vec::new();
    let Resolved::Found(route) = r.resolve(Some(Method::Get), "/i/_search", &mut bound) else {
        panic!("found");
    };
    assert!(route.accepts("size") && route.accepts("index") && !route.accepts("from"));
    assert_eq!(
        route.candidates().collect::<Vec<_>>(),
        ["q", "size", "index"]
    );
}

#[test]
fn bad_and_duplicate_patterns_are_refused() {
    let dup = Router::new()
        .route(Method::Get, "/{a}/x", &[], ok)
        .and_then(|r| r.route(Method::Get, "/{b}/x", &[], ok));
    assert_eq!(
        dup.err(),
        Some(RouteError::Duplicate {
            method: Method::Get,
            pattern: "/{b}/x"
        })
    );
    assert!(
        Router::new()
            .route(Method::Get, "/{a}/x", &[], ok)
            .and_then(|r| r.route(Method::Post, "/{b}/x", &[], ok))
            .is_ok()
    );
    for bad in ["/{}", "/a{b}", "/{a", "/{{a}}"] {
        assert_eq!(
            Router::new().route(Method::Get, bad, &[], ok).err(),
            Some(RouteError::BadPattern(bad))
        );
    }
}

#[test]
fn the_segment_limit_holds_at_max_and_refuses_one_more() {
    let at = "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p";
    let over = "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q";
    assert!(Router::new().route(Method::Get, at, &[], ok).is_ok());
    assert_eq!(
        Router::new().route(Method::Get, over, &[], ok).err(),
        Some(RouteError::TooManySegments(over))
    );
}

#[test]
fn the_first_position_that_differs_decides_which_route_is_more_explicit() {
    let r = Router::new()
        .route(Method::Get, "/{a}/lit", &[], ok)
        .and_then(|r| r.route(Method::Get, "/lit/{b}", &[], ok))
        .expect("routes register");
    let (param_first, literal_first) = (&r.routes[0], &r.routes[1]);
    assert!(more_explicit(literal_first, param_first));
    assert!(!more_explicit(param_first, literal_first));
    assert!(!more_explicit(param_first, param_first));
}

/// `cargo test -p oss-rest --release router_bench -- --ignored --nocapture`
#[test]
#[ignore = "timing only"]
fn router_bench() {
    let mut pats: Vec<&'static str> = Vec::new();
    for a in 0..120 {
        let lit: &'static str = Box::leak(format!("_x{a}").into_boxed_str());
        for shape in 0..5 {
            let p = match shape {
                0 => format!("/{lit}"),
                1 => format!("/{lit}/{{id}}"),
                2 => format!("/{{index}}/{lit}"),
                3 => format!("/{{index}}/{lit}/{{id}}"),
                _ => format!("/_plugins/{lit}/{{a}}/stats"),
            };
            pats.push(Box::leak(p.into_boxed_str()));
        }
    }
    let mut r = Router::new();
    for p in &pats {
        r = r.route(Method::Get, p, &[], ok).expect("registers");
    }
    let paths = [
        "/_x7",
        "/logs-2026/_doc/12",
        "/logs-2026/_x119/abc",
        "/_plugins/_x60/n1/stats",
        "/nothing/here/at/all",
    ];
    let mut bound = Vec::new();
    let n = 200_000;
    let t = std::time::Instant::now();
    let mut hit = 0usize;
    for i in 0..n {
        if let Resolved::Found(_) = r.resolve(Some(Method::Get), paths[i % paths.len()], &mut bound)
        {
            hit += 1;
        }
    }
    let el = t.elapsed();
    println!(
        "routes={} hit={hit} ns/resolve={}",
        pats.len(),
        el.as_nanos() / n as u128
    );
}

/// The full scan the trie replaced: the oracle for the differential test.
fn scan(r: &Router, m: Method, path: &str) -> (Option<&'static str>, MethodSet) {
    let mut best: Option<&Route> = None;
    let mut methods = MethodSet::EMPTY;
    for route in &r.routes {
        if !matches(route, path) {
            continue;
        }
        methods.insert(route.method);
        if route.method == m && best.is_none_or(|b| more_explicit(route, b)) {
            best = Some(route);
        }
    }
    (best.map(Route::pattern), methods)
}

#[test]
fn the_trie_resolves_like_the_full_scan() {
    let pats = [
        "/",
        "/_search",
        "/{index}",
        "/{index}/_search",
        "/{index}/{type}",
        "/_cat/{what}",
        "/_cat/indices",
        "/{index}/_doc/{id}",
        "/_plugins/_x/{a}/stats",
        "/_plugins/{p}/{a}/stats",
        "/{index}/{x}/{y}",
        "/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p",
        "/_nodes/{n}/stats",
    ];
    let mut r = Router::new();
    for (i, p) in pats.iter().enumerate() {
        let m = if i % 3 == 0 {
            Method::Post
        } else {
            Method::Get
        };
        r = r.route(m, p, &[], ok).expect("registers");
    }
    let segs = [
        "", "_search", "a", "_cat", "indices", "_doc", "_plugins", "_x", "stats", "b", "_nodes",
    ];
    let mut paths = vec![String::new(), "/".to_owned()];
    for a in segs {
        for b in segs {
            for c in segs {
                paths.push(format!("/{a}/{b}/{c}"));
                paths.push(format!("/{a}/{b}"));
                paths.push(format!("/{a}/{b}/{c}/stats"));
                paths.push(format!("/_plugins/{a}/{b}/{c}"));
            }
        }
    }
    paths.push("/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p".to_owned());
    paths.push("/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q".to_owned());
    let mut bound = Vec::new();
    for path in &paths {
        for m in [Method::Get, Method::Post] {
            let (want, methods) = scan(&r, m, path);
            match r.resolve(Some(m), path, &mut bound) {
                Resolved::Found(route) => assert_eq!(Some(route.pattern()), want, "{path}"),
                Resolved::OtherMethods(got) => {
                    assert_eq!((None, got), (want, methods), "{path}");
                }
                Resolved::NotFound => {
                    assert_eq!((want, methods), (None, MethodSet::EMPTY), "{path}")
                }
            }
        }
    }
}

#[test]
fn a_gated_route_is_absent_while_its_gate_is_off() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate = Arc::new(AtomicBool::new(false));
    let r = Router::new()
        .route(Method::Get, "/_plain", &[], ok)
        .map(|r| r.gated(Some(Arc::clone(&gate))))
        .and_then(|r| r.route(Method::Get, "/_plugins/_x", &[], ok))
        .and_then(|r| r.prefix("/_plugins/_y", ok))
        .map(|r| r.gated(None))
        .and_then(|r| r.route(Method::Get, "/_after", &[], ok))
        .expect("routes register");
    let mut bound = Vec::new();
    assert!(matches!(
        r.resolve(Some(Method::Get), "/_plugins/_x", &mut bound),
        Resolved::NotFound
    ));
    assert!(matches!(
        r.resolve(Some(Method::Post), "/_plugins/_x", &mut bound),
        Resolved::NotFound
    ));
    assert!(found(&r, Method::Get, "/_plugins/_y/z").is_none());
    assert!(found(&r, Method::Get, "/_plain").is_some());
    assert!(
        found(&r, Method::Get, "/_after").is_some(),
        "None ends the gate"
    );
    assert_eq!(
        r.routes().len(),
        4,
        "a listing names every route registered, gate off or on"
    );
    let gated: Vec<_> = r
        .gated_routes()
        .into_iter()
        .filter(|(_, _, g)| g.is_some())
        .map(|(_, p, _)| p)
        .collect();
    assert_eq!(gated, ["/_plugins/_x", "/_plugins/_y"], "with its gate");
    assert_eq!(
        r.live_routes(),
        [
            (Some(Method::Get), "/_plain"),
            (Some(Method::Get), "/_after")
        ],
        "a live listing leaves out what its gate turns off"
    );
    gate.store(true, Ordering::Relaxed);
    assert_eq!(r.live_routes().len(), 4, "and lists it once on");
    assert!(found(&r, Method::Get, "/_plugins/_x").is_some());
    assert!(found(&r, Method::Get, "/_plugins/_y/z").is_some());
}
