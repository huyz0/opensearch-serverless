//! Java's answers on a fake stock cluster and a fake clock.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Ask, Asker, Holds, MAX_KEPT, Place, Says};

const WINDOW: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Fake {
    says: Mutex<HashMap<String, Says>>,
    asked: AtomicUsize,
    auth: Mutex<Vec<Option<String>>>,
    unanswered: std::sync::atomic::AtomicBool,
    secured: std::sync::atomic::AtomicBool,
    uuid: Mutex<Option<Arc<str>>>,
}

impl Fake {
    fn set(&self, name: &str, says: Says) {
        self.says.lock().unwrap().insert(name.to_owned(), says);
    }
}

impl Ask for Arc<Fake> {
    fn ask(&self, name: &str, asker: Asker<'_>) -> Says {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let auth = match asker {
            Asker::Client(authorization) => authorization.map(str::to_owned),
            Asker::Route => Some("route".to_owned()),
        };
        self.auth.lock().unwrap().push(auth);
        self.says
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or(Says::Lacks)
    }

    fn secured(&self) -> Option<bool> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        (!self.unanswered.load(Ordering::SeqCst)).then_some(self.secured.load(Ordering::SeqCst))
    }

    fn cluster_uuid(&self) -> Option<Arc<str>> {
        self.uuid.lock().unwrap().clone()
    }
}

struct Clock(Mutex<Instant>);

impl Clock {
    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        *now = now.checked_add(by).expect("a test clock in range");
    }
}

fn holds() -> (Holds, Arc<Fake>, Arc<Clock>) {
    let fake = Arc::new(Fake::default());
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let now = Arc::clone(&clock);
    let holds = Holds::new(
        Box::new(Arc::clone(&fake)),
        WINDOW,
        Box::new(move || *now.0.lock().unwrap()),
    );
    (holds, fake, clock)
}

/// Where a write to `name` goes, from origin 1, with room to ask.
fn place(h: &Holds, name: &str, auth: Option<&str>) -> Place {
    h.place(name, auth, 1, 8)
}

#[test]
fn only_a_404_keeps_a_write_here_and_answers_are_kept_a_window() {
    let (h, fake, clock) = holds();
    fake.set("java-logs", Says::Holds);
    assert_eq!(place(&h, "java-logs", Some("Basic eDp5")), Place::There);
    assert_eq!(place(&h, "new-logs", None), Place::Here);
    for _ in 0..10 {
        assert_eq!(place(&h, "java-logs", None), Place::There);
        assert_eq!(place(&h, "new-logs", None), Place::Here);
    }
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2, "asked once a name");
    assert_eq!(
        fake.auth
            .lock()
            .unwrap()
            .first()
            .cloned()
            .flatten()
            .as_deref(),
        Some("Basic eDp5"),
        "the client's credentials go with the question"
    );
    clock.advance(WINDOW);
    fake.set("new-logs", Says::Holds);
    assert_eq!(
        place(&h, "new-logs", None),
        Place::There,
        "asked again after a window"
    );
    assert_eq!(fake.asked.load(Ordering::SeqCst), 3);
}

#[test]
fn any_other_answer_refuses_the_write_and_is_not_kept() {
    let (h, fake, _) = holds();
    fake.set("locked", Says::Denied(403));
    assert_eq!(place(&h, "locked", None), Place::Denied(403));
    fake.set("locked", Says::Unsure);
    assert_eq!(place(&h, "locked", None), Place::Unknown);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
    fake.set("locked", Says::Lacks);
    assert_eq!(place(&h, "locked", None), Place::Here);
}

#[test]
fn a_changed_upstream_is_asked_afresh() {
    let (h, fake, _) = holds();
    fake.set("logs", Says::Holds);
    assert_eq!(h.place("logs", None, 1, 8), Place::There);
    fake.set("logs", Says::Lacks);
    assert_eq!(h.place("logs", None, 2, 8), Place::Here);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
}

#[test]
fn questions_past_the_bound_are_refused_busy() {
    let (h, fake, _) = holds();
    h.asking.store(2, Ordering::SeqCst);
    assert_eq!(h.place("logs", None, 1, 2), Place::Busy);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 0);
    h.asking.store(1, Ordering::SeqCst);
    assert_eq!(h.place("logs", None, 1, 2), Place::Here);
    assert_eq!(
        h.asking.load(Ordering::SeqCst),
        1,
        "its own question given back"
    );
}

#[test]
fn kept_answers_never_grow_past_their_bound() {
    let (h, fake, _) = holds();
    for i in 0..=MAX_KEPT {
        assert_eq!(place(&h, &format!("n-{i}"), None), Place::Here);
    }
    assert_eq!(
        h.kept.lock().unwrap().len(),
        1,
        "emptied, then the last kept"
    );
    assert_eq!(place(&h, "n-0", None), Place::Here);
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        MAX_KEPT.saturating_add(2)
    );
}

#[test]
fn a_look_at_the_plugins_is_kept_a_period_and_an_origin() {
    let (h, fake, clock) = holds();
    let period = Duration::from_secs(60);
    assert_eq!(h.secured(1, period), Some(false));
    assert_eq!(h.secured(1, period), Some(false));
    assert_eq!(fake.asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.secured(2, period),
        Some(false),
        "a new origin is looked at"
    );
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
    clock.advance(period);
    assert_eq!(h.secured(2, period), Some(false));
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        3,
        "looked at again after the period"
    );
}

#[test]
fn an_unanswered_look_is_kept_a_window_and_one_look_runs_at_a_time() {
    let (h, fake, clock) = holds();
    let period = Duration::from_secs(60);
    fake.unanswered.store(true, Ordering::SeqCst);
    assert_eq!(h.secured(1, period), None);
    assert_eq!(h.secured(1, period), None);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 1, "kept a window");
    fake.unanswered.store(false, Ordering::SeqCst);
    clock.advance(WINDOW);
    h.looking.store(true, Ordering::SeqCst);
    assert_eq!(h.secured(1, period), None, "another look is in flight");
    assert_eq!(fake.asked.load(Ordering::SeqCst), 1);
    h.looking.store(false, Ordering::SeqCst);
    assert_eq!(h.secured(1, period), Some(false));
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
}

#[test]
fn a_create_takes_only_an_answer_the_route_node_asked_within_a_second() {
    let (h, fake, clock) = holds();
    assert_eq!(place(&h, "logs", Some("Basic dTpw")), Place::Here);
    assert_eq!(h.place_fresh("logs", 1, 8), Place::Here);
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        2,
        "an answer given to a client's credentials is not taken"
    );
    assert_eq!(place(&h, "anon", None), Place::Here);
    assert_eq!(h.place_fresh("anon", 1, 8), Place::Here);
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        4,
        "nor one given to a client with no credentials"
    );
    assert_eq!(h.place_fresh("logs", 1, 8), Place::Here);
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        4,
        "the second check of one create takes the first's answer"
    );
    clock.advance(super::FRESH);
    fake.set("logs", Says::Holds);
    assert_eq!(h.place_fresh("logs", 1, 8), Place::There, "asked again");
    assert_eq!(fake.asked.load(Ordering::SeqCst), 5);
    assert_eq!(
        fake.auth.lock().unwrap().last(),
        Some(&Some("route".to_owned())),
        "a create asks as the route node"
    );
}

#[test]
fn more_indices_than_are_read_is_kept_as_held() {
    let (h, fake, _) = holds();
    fake.set("wide", Says::TooMany);
    assert_eq!(place(&h, "wide", None), Place::TooMany);
    assert_eq!(place(&h, "wide", None), Place::TooMany);
    assert_eq!(fake.asked.load(Ordering::SeqCst), 1, "kept a window");
}

#[test]
fn a_write_never_takes_an_answer_the_route_node_asked_as_itself() {
    let (h, fake, _) = holds();
    fake.set("logs", Says::Holds);
    assert_eq!(h.place_fresh("logs", 1, 8), Place::There);
    fake.set("logs", Says::Denied(403));
    assert_eq!(
        place(&h, "logs", Some("Basic dTpw")),
        Place::Denied(403),
        "the client is asked with its own credentials"
    );
    assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
}

// docs/specs/unlisted-indices AC-38
#[test]
fn a_look_that_finds_the_plugin_but_not_the_cluster_is_kept_only_a_window() {
    let (h, fake, clock) = holds();
    let period = Duration::from_secs(60);
    fake.secured.store(true, Ordering::SeqCst);
    assert_eq!(h.secured(1, period), Some(true));
    assert_eq!(h.cluster_uuid(1), None);
    clock.advance(WINDOW);
    *fake.uuid.lock().unwrap() = Some(Arc::from("u1"));
    assert_eq!(h.secured(1, period), Some(true));
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        2,
        "looked at again after a window"
    );
    assert_eq!(h.cluster_uuid(1).as_deref(), Some("u1"));
    assert_eq!(
        h.cluster_uuid(2),
        None,
        "only for the origin it was read from"
    );
    clock.advance(WINDOW);
    assert_eq!(h.secured(1, period), Some(true));
    assert_eq!(
        fake.asked.load(Ordering::SeqCst),
        2,
        "a named cluster is kept a period"
    );
}
