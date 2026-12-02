use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{JobKind, JobLoop};

const WAIT: Duration = Duration::from_secs(5);

/// A kind that lists a fixed set of `(tenant, id)` once per pass unless the
/// id is already marked in flight, and reports what ran.
struct Fake {
    items: Vec<(String, String)>,
    inflight: Mutex<Vec<String>>,
    ran: SyncSender<String>,
    released: AtomicUsize,
    closed: AtomicUsize,
}

impl Fake {
    fn new(items: &[(&str, &str)], ran: SyncSender<String>) -> Arc<Self> {
        Arc::new(Self {
            items: items
                .iter()
                .map(|(t, i)| ((*t).to_owned(), (*i).to_owned()))
                .collect(),
            inflight: Mutex::new(Vec::new()),
            ran,
            released: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
        })
    }
}

impl JobKind for Fake {
    type Item = (String, String);

    fn name(&self) -> &'static str {
        "fake"
    }

    fn collect(&self, _: i64, _: &[&str]) -> Vec<Self::Item> {
        let mut marked = self.inflight.lock().unwrap();
        let mut listed = Vec::new();
        for item in &self.items {
            if !marked.contains(&item.1) {
                marked.push(item.1.clone());
                listed.push(item.clone());
            }
        }
        listed
    }

    fn tenant(&self, item: &Self::Item) -> String {
        item.0.clone()
    }

    fn execute(&self, item: &Self::Item, _: i64) {
        self.ran.send(item.1.clone()).unwrap();
    }

    fn release(&self, item: &Self::Item) {
        self.released.fetch_add(1, Ordering::SeqCst);
        self.inflight.lock().unwrap().retain(|id| *id != item.1);
    }

    fn close(&self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_pass_runs_what_the_kind_lists_once() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1"), ("b", "m2")], tx);
    let mut jobs = JobLoop::new(2, 2, 8);
    jobs.register(Arc::clone(&kind));
    assert_eq!(jobs.pass(0, &["n1"]), 0);
    let mut seen = vec![
        rx.recv_timeout(WAIT).unwrap(),
        rx.recv_timeout(WAIT).unwrap(),
    ];
    seen.sort();
    assert_eq!(seen, ["m1", "m2"]);
    // Still marked in flight: a second pass lists nothing.
    assert_eq!(jobs.pass(1, &["n1"]), 0);
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_refused_item_is_released_so_it_is_listed_again() {
    let (tx, _rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1"), ("a", "m2"), ("a", "m3")], tx);
    // One worker blocked by nothing: queue of 0 refuses every item.
    let mut jobs = JobLoop::new(1, 1, 0);
    jobs.register(Arc::clone(&kind));
    assert_eq!(jobs.pass(0, &["n1"]), 3);
    assert_eq!(kind.released.load(Ordering::SeqCst), 3);
    assert_eq!(jobs.skipped(), 3);
    // Released, so the next pass lists them again.
    assert_eq!(jobs.pass(1, &["n1"]), 3);
}

#[test]
fn stop_closes_each_kind_after_the_workers_finish() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1")], tx);
    let mut jobs = JobLoop::new(1, 1, 4);
    jobs.register(Arc::clone(&kind));
    jobs.pass(0, &["n1"]);
    rx.recv_timeout(WAIT).unwrap();
    jobs.stop();
    assert_eq!(kind.closed.load(Ordering::SeqCst), 1);
}
