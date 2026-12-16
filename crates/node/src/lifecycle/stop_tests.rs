use std::sync::{Arc, Mutex};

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

fn bus() -> (Bus, Arc<Rec>) {
    let rec = Arc::new(Rec::default());
    let bus = Bus::default();
    assert!(bus.set(rec.clone()));
    (bus, rec)
}

// Spec: docs/specs/stop-drain/SPEC.md AC-1
#[test]
fn a_wait_of_zero_leaves_the_node_ready_and_tells_no_plugin() {
    let (bus, rec) = bus();
    let readiness = Readiness::new();
    assert_eq!(stop_drain(&readiness, &bus, Duration::ZERO), StopDrain::Off);
    assert!(readiness.ready());
    assert!(rec.0.lock().unwrap().is_empty());
    assert_eq!(StopDrain::Off.left(), Duration::ZERO);
}

// Spec: docs/specs/stop-drain/SPEC.md AC-2
#[test]
fn a_ready_node_drains_once_and_waits_the_whole_wait() {
    let (bus, rec) = bus();
    let readiness = Readiness::new();
    let wait = Duration::from_secs(10);
    let drain = stop_drain(&readiness, &bus, wait);
    assert!(!readiness.ready());
    assert_eq!(readiness.state(), "draining");
    let StopDrain::Wait {
        left,
        already_draining,
    } = drain
    else {
        panic!("{drain:?}");
    };
    assert!(!already_draining);
    assert!(left > Duration::from_secs(9) && left <= wait, "{left:?}");
    assert_eq!(drain.left(), left);
    assert_eq!(*rec.0.lock().unwrap(), ["node.stopping"]);
}

// Spec: docs/specs/stop-drain/SPEC.md AC-3
#[test]
fn a_node_drained_before_the_stop_waits_only_what_is_left() {
    let (bus, rec) = bus();
    let readiness = Readiness::new();
    assert!(readiness.start_draining());
    std::thread::sleep(Duration::from_millis(60));
    let drain = stop_drain(&readiness, &bus, Duration::from_millis(50));
    assert_eq!(
        drain,
        StopDrain::Wait {
            left: Duration::ZERO,
            already_draining: true
        }
    );
    let longer = stop_drain(&readiness, &bus, Duration::from_secs(10));
    assert!(longer.left() < Duration::from_millis(9_950), "{longer:?}");
    assert!(
        rec.0.lock().unwrap().is_empty(),
        "the earlier drain told them"
    );
}

// Spec: docs/specs/stop-drain/SPEC.md AC-4
#[test]
fn a_node_still_warming_does_not_wait() {
    let (bus, rec) = bus();
    let readiness = Readiness::warming();
    let drain = stop_drain(&readiness, &bus, Duration::from_secs(10));
    assert_eq!(drain, StopDrain::NeverReady);
    assert_eq!(drain.left(), Duration::ZERO);
    assert!(rec.0.lock().unwrap().is_empty());
    assert!(readiness.start_draining(), "drained by an operator");
    assert_eq!(
        stop_drain(&readiness, &bus, Duration::from_secs(10)),
        StopDrain::NeverReady,
        "a drained node still warming was never ready either"
    );
}

#[test]
fn a_drain_is_timed_from_its_start() {
    let readiness = Readiness::new();
    assert_eq!(readiness.draining_for(), None);
    assert!(readiness.start_draining());
    assert!(!readiness.start_draining());
    assert!(readiness.draining_for().is_some());
}
