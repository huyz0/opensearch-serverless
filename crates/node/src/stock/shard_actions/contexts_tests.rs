//! The context store's bounds, expiry and sessions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::search::ContextId;
use oss_transport::exception::RemoteException;

use super::contexts::{Contexts, Limits};
use super::{Row, Searched, Top};

struct Held(usize, Top);

impl Searched for Held {
    fn top(&self) -> &Top {
        &self.1
    }

    fn rows(&self, _: &[usize]) -> Result<Vec<Row>, RemoteException> {
        Ok(Vec::new())
    }

    fn bytes(&self) -> usize {
        self.0
    }
}

fn held(bytes: usize) -> Arc<dyn Searched> {
    Arc::new(Held(
        bytes,
        Top {
            total: 0,
            exact: true,
            max_score: None,
            scores: Vec::new(),
            timed_out: false,
            terminated_early: None,
            aggregations: Vec::new(),
            sorted: None,
        },
    ))
}

const MINUTE: Duration = Duration::from_secs(60);

fn small() -> Contexts {
    Contexts::new(
        "s",
        Limits {
            count: 2,
            bytes: 100,
        },
    )
}

#[test]
fn a_context_is_found_until_freed() {
    let contexts = small();
    let now = Instant::now();
    let id = contexts.put(held(10), MINUTE, now).unwrap();
    assert_eq!(id.session, "s");
    assert!(contexts.get(&id, now).is_some());
    assert_eq!(contexts.held(), (1, 10));
    assert!(contexts.free(&id));
    assert!(contexts.get(&id, now).is_none());
    assert_eq!(contexts.held(), (0, 0));
    assert!(!contexts.free(&id));
}

#[test]
fn ids_are_never_reused_and_unkept_ones_name_nothing() {
    let contexts = small();
    let now = Instant::now();
    let a = contexts.put(held(1), MINUTE, now).unwrap();
    let unkept = contexts.unkept();
    let b = contexts.put(held(1), MINUTE, now).unwrap();
    assert!(a.id < unkept.id && unkept.id < b.id);
    assert!(contexts.get(&unkept, now).is_none());
    assert!(!contexts.free(&unkept));
}

#[test]
fn the_count_and_byte_bounds_refuse_a_new_context() {
    let contexts = small();
    let now = Instant::now();
    let a = contexts.put(held(60), MINUTE, now).unwrap();
    assert!(
        contexts.put(held(41), MINUTE, now).is_err(),
        "past 100 bytes"
    );
    contexts.put(held(40), MINUTE, now).unwrap();
    assert!(
        contexts.put(held(0), MINUTE, now).is_err(),
        "past 2 contexts"
    );
    assert!(contexts.free(&a));
    contexts.put(held(0), MINUTE, now).unwrap();
    assert!(
        contexts.put(held(usize::MAX), MINUTE, now).is_err(),
        "an overflowing size"
    );
}

#[test]
fn an_expired_context_is_dropped_and_frees_its_room() {
    let contexts = small();
    let now = Instant::now();
    let old = contexts.put(held(100), MINUTE, now).unwrap();
    let later = now + MINUTE;
    assert!(
        contexts.get(&old, later).is_none(),
        "expired at its keep-alive"
    );
    assert_eq!(contexts.held(), (0, 0));
    let id = contexts.put(held(100), MINUTE, later).unwrap();
    assert!(contexts.get(&id, later).is_some());
    let full = contexts.put(held(1), MINUTE, later).unwrap_err();
    assert!(
        full.message
            .unwrap()
            .contains("1 holding 100 bytes (bounds 2 and 100)")
    );
    contexts.put(held(1), MINUTE, later + MINUTE).unwrap();
}

#[test]
fn another_session_names_nothing() {
    let contexts = small();
    let now = Instant::now();
    let id = contexts.put(held(1), MINUTE, now).unwrap();
    let other = ContextId {
        session: "t".to_owned(),
        id: id.id,
    };
    assert!(contexts.get(&other, now).is_none());
    assert!(!contexts.free(&other));
    assert!(contexts.get(&id, now).is_some());
}
