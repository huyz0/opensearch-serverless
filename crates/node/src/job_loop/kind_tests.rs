use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Driver, JobKind, Pool};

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
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(2, 2, 8)));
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
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(1, 1, 0)));
    assert_eq!(jobs.pass(0, &["n1"]), 3);
    assert_eq!(kind.released.load(Ordering::SeqCst), 3);
    assert_eq!(jobs.skipped(), 3);
    // Released, so the next pass lists them again.
    assert_eq!(jobs.pass(1, &["n1"]), 3);
}

#[test]
fn close_calls_the_kinds_close() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1")], tx);
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(1, 1, 4)));
    jobs.pass(0, &["n1"]);
    rx.recv_timeout(WAIT).unwrap();
    jobs.close();
    assert_eq!(kind.closed.load(Ordering::SeqCst), 1);
}

/// A task registry that counts what began and ended, and cancels on demand.
struct Registry {
    begun: AtomicUsize,
    ended: Arc<AtomicUsize>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    refuse: bool,
}

impl super::RunTasks for Registry {
    fn begin(&self, _: &str, _: &str) -> Option<super::RunTask> {
        if self.refuse {
            return None;
        }
        self.begun.fetch_add(1, Ordering::SeqCst);
        let ended = Arc::clone(&self.ended);
        Some(super::RunTask::new(Arc::clone(&self.cancel), move || {
            ended.fetch_add(1, Ordering::SeqCst);
        }))
    }
}

fn registry(refuse: bool) -> Arc<Registry> {
    Arc::new(Registry {
        begun: AtomicUsize::new(0),
        ended: Arc::new(AtomicUsize::new(0)),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        refuse,
    })
}

#[test]
fn a_run_registers_as_a_task_and_ends_it() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1")], tx);
    let tasks = registry(false);
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(1, 1, 4)))
        .with_tasks(Arc::clone(&tasks) as _);
    jobs.pass(0, &["n1"]);
    rx.recv_timeout(WAIT).unwrap();
    for _ in 0..50 {
        if tasks.ended.load(Ordering::SeqCst) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(tasks.begun.load(Ordering::SeqCst), 1);
    assert_eq!(tasks.ended.load(Ordering::SeqCst), 1);
}

#[test]
fn a_cancelled_run_is_not_executed_and_its_slot_is_not_listed_again() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1")], tx);
    let tasks = registry(false);
    tasks.cancel.store(true, Ordering::SeqCst);
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(1, 1, 4)))
        .with_tasks(Arc::clone(&tasks) as _);
    jobs.pass(0, &["n1"]);
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(kind.released.load(Ordering::SeqCst), 0);
    // Still marked in flight: the next pass lists nothing.
    assert_eq!(jobs.pass(1, &["n1"]), 0);
    assert_eq!(tasks.begun.load(Ordering::SeqCst), 1);
}

#[test]
fn a_refused_registration_skips_and_releases_the_run() {
    let (tx, rx) = sync_channel(16);
    let kind = Fake::new(&[("a", "m1")], tx);
    let jobs = Driver::new(Arc::clone(&kind), Arc::new(Pool::new(1, 1, 4)))
        .with_tasks(registry(true) as _);
    assert_eq!(jobs.pass(0, &["n1"]), 1);
    assert_eq!(kind.released.load(Ordering::SeqCst), 1);
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}
