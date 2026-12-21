//! `GET /_serverless/ready`, `POST /_serverless/drain` and
//! `GET /_serverless/drain`.
//!
//! Ported from the shell's `ServerlessReadyHandler` and
//! `ServerlessDrainHandler`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::Readiness;
use crate::lifecycle_bus::Bus;

/// Registers the two routes over `readiness`; a drain answers after `settle`,
/// which the node's configuration bounds to a minute.
///
/// # Errors
///
/// [`RouteError`] when a route is registered twice.
pub fn routes(
    router: Router,
    readiness: Arc<Readiness>,
    settle: Duration,
    events: Bus,
) -> Result<Router, RouteError> {
    let probe = Arc::clone(&readiness);
    let router = router.route(
        Method::Get,
        "/_serverless/ready",
        &[],
        move |_: &mut Request<'_>, resp: &mut Response<'_>| ready(&probe, resp),
    )?;
    let watched = Arc::clone(&readiness);
    let router = router.route(
        Method::Post,
        "/_serverless/drain",
        &[],
        move |_: &mut Request<'_>, resp: &mut Response<'_>| {
            drain(&readiness, settle, &events, resp)
        },
    )?;
    router.route(
        Method::Get,
        "/_serverless/drain",
        &[],
        move |_: &mut Request<'_>, resp: &mut Response<'_>| {
            resp.send(200, JSON, drain_status(&watched, settle).as_bytes())
        },
    )
}

/// How far the drain is: the evacuation's status when the node holds
/// copies, else whether it drains and has settled. Every answer names
/// `drained` and `evacuates`.
fn drain_status(readiness: &Readiness, settle: Duration) -> String {
    let settled = readiness.settled(settle);
    if let Some(evacuation) = readiness.evacuation() {
        return evacuation.status(settled);
    }
    // ALLOC: one short status body a request.
    format!(
        r#"{{"drained":{settled},"state":"{}","evacuates":false}}"#,
        readiness.state()
    )
}

/// With copies held, starts draining, then the evacuation, and answers its
/// status; `None` when the node evacuates nothing.
fn evacuate(readiness: &Readiness, settle: Duration, events: &Bus) -> Option<String> {
    let evacuation = readiness.evacuation()?;
    // Draining is set before the evacuation starts: the holder refuses
    // every confirm request from here on. The answer says how far it is;
    // a caller asks again until `drained` is true.
    begin(readiness, events);
    evacuation.start();
    Some(evacuation.status(readiness.settled(settle)))
}

fn ready(readiness: &Readiness, resp: &mut Response<'_>) -> Result<(), RestError> {
    // The local-copy disk gone or another reads as not ready
    // (docs/specs/ebs-disk-mark); the lease reads what this probe found.
    let disk_lost = readiness.probe_disk();
    if readiness.ready() && !disk_lost {
        resp.send(200, JSON, br#"{"ready":true,"state":"ready"}"#)
    } else {
        let body = format!(r#"{{"ready":false,"state":"{}"}}"#, readiness.state());
        resp.send(503, JSON, body.as_bytes())
    }
}

fn drain(
    readiness: &Readiness,
    settle: Duration,
    events: &Bus,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    if let Some(status) = evacuate(readiness, settle, events) {
        return resp.send(200, JSON, status.as_bytes());
    }
    if !begin(readiness, events) {
        return resp.send(200, JSON, br#"{"drained":false,"already":true}"#);
    }
    let started = Instant::now();
    // The role leaves the lease at its next renewal; coordinators see it
    // within a refresh after that.
    std::thread::sleep(settle);
    let body = format!(
        r#"{{"drained":true,"took_millis":{}}}"#,
        started.elapsed().as_millis()
    );
    resp.send(200, JSON, body.as_bytes())
}

/// Milliseconds since the epoch, zero if the clock is before it.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Starts the drain and, the first time, tells the plugins the node is
/// stopping; whether this call started it.
pub(super) fn begin(readiness: &Readiness, events: &Bus) -> bool {
    let first = readiness.start_draining();
    if first {
        events.publish("node.stopping", "", "", now_ms());
    }
    first
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use oss_ext::lifecycle::Event;

    use super::*;
    use crate::lifecycle_bus::Events;

    #[derive(Default)]
    struct Rec(Mutex<Vec<String>>);

    impl Events for Rec {
        fn publish(&self, event: &Event) {
            self.0.lock().unwrap().push(event.kind.clone());
        }
    }

    #[test]
    fn the_first_drain_tells_the_plugins_and_a_second_does_not() {
        let rec = Arc::new(Rec::default());
        let bus = Bus::default();
        assert!(bus.set(rec.clone()));
        let readiness = Readiness::new();
        assert!(begin(&readiness, &bus));
        assert!(!begin(&readiness, &bus));
        assert_eq!(*rec.0.lock().unwrap(), ["node.stopping"]);
    }

    /// Records each start and whether the node drained by then.
    struct Fake {
        readiness: Arc<Readiness>,
        starts: Mutex<Vec<bool>>,
    }

    impl super::super::Evacuate for Fake {
        fn start(&self) {
            let draining = self.readiness.state() == "draining";
            self.starts.lock().unwrap().push(draining);
        }

        fn status(&self, settled: bool) -> String {
            format!("status settled={settled}")
        }
    }

    // docs/specs/ebs-drain AC-12
    #[test]
    fn a_drain_with_copies_starts_draining_before_the_evacuation_and_answers_its_status() {
        let readiness = Arc::new(Readiness::new());
        let fake = Arc::new(Fake {
            readiness: Arc::clone(&readiness),
            starts: Mutex::default(),
        });
        let bus = Bus::default();
        assert_eq!(evacuate(&readiness, Duration::ZERO, &bus), None);
        assert!(readiness.ready(), "nothing to evacuate: the caller drains");
        assert!(readiness.set_evacuation(fake.clone()));
        assert!(!readiness.set_evacuation(fake.clone()), "set once");
        let long = Duration::from_secs(3600);
        assert_eq!(
            evacuate(&readiness, long, &bus).as_deref(),
            Some("status settled=false"),
            "not settled: the lease may still say search"
        );
        assert_eq!(drain_status(&readiness, long), "status settled=false");
        assert_eq!(
            evacuate(&readiness, Duration::ZERO, &bus).as_deref(),
            Some("status settled=true")
        );
        assert_eq!(
            *fake.starts.lock().unwrap(),
            [true, true],
            "each start comes after draining is set; the evacuation starts once itself"
        );
    }

    // docs/specs/ebs-drain AC-12
    #[test]
    fn without_copies_the_drain_status_says_drained_once_draining_has_settled() {
        let readiness = Readiness::new();
        let long = Duration::from_secs(3600);
        assert_eq!(
            drain_status(&readiness, Duration::ZERO),
            r#"{"drained":false,"state":"ready","evacuates":false}"#
        );
        assert!(readiness.start_draining());
        assert_eq!(
            drain_status(&readiness, long),
            r#"{"drained":false,"state":"draining","evacuates":false}"#
        );
        assert_eq!(
            drain_status(&readiness, Duration::ZERO),
            r#"{"drained":true,"state":"draining","evacuates":false}"#
        );
    }
}
