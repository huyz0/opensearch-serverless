//! A request observer is told each routed request's method, route pattern,
//! status and handler time (docs/specs/request-counters).

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_rest::{Exception, JSON, Method, Request, RequestObserver, Response, RestError, Router};
use support::{Client, get, small, start};

type Seen = Vec<(Method, &'static str, u16, Duration)>;

#[derive(Default)]
struct Log(Mutex<Seen>);

impl RequestObserver for Log {
    fn observed(&self, method: Method, pattern: &'static str, status: u16, elapsed: Duration) {
        self.0
            .lock()
            .expect("lock")
            .push((method, pattern, status, elapsed));
    }
}

fn slow(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    std::thread::sleep(Duration::from_millis(30));
    resp.send(201, JSON, b"{}")
}

fn refuses(_: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), RestError> {
    Err(RestError::exception(
        503,
        Exception::new("unavailable", "not now"),
    ))
}

// AC-6
#[test]
fn an_observer_sees_the_route_the_status_and_the_time() {
    let log = Arc::new(Log::default());
    let router = Router::new()
        .route(Method::Get, "/slow/{id}", &[], slow)
        .expect("route")
        .route(Method::Get, "/no", &[], refuses)
        .expect("route")
        .with_request_observer(Arc::clone(&log) as Arc<dyn RequestObserver>);
    let server = start(small(), router);
    for (path, status) in [("/slow/7", 201), ("/no", 503), ("/missing", 400)] {
        let mut c = Client::connect(server.local_addr());
        assert_eq!(c.request(&get(path)).status, status, "{path}");
    }
    server.shutdown();
    let mut seen = log.0.lock().expect("lock").clone();
    assert_eq!(seen.len(), 2, "a path with no route is not observed");
    // Each connection is served on its own thread and the observer runs after the answer is
    // written, so the two requests may be told in either order: compare them by route.
    seen.sort_by_key(|s| s.1);
    let (no, slow) = (&seen[0], &seen[1]);
    assert_eq!((no.0, no.1, no.2), (Method::Get, "/no", 503));
    assert_eq!((slow.0, slow.1, slow.2), (Method::Get, "/slow/{id}", 201));
    assert!(slow.3 >= Duration::from_millis(30), "{:?}", slow.3);
}
