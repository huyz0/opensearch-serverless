use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Pool, Submitted};

const WAIT: Duration = Duration::from_secs(5);

/// An item that reports it started, then blocks until released.
fn gated(
    started: &SyncSender<String>,
    tag: &str,
    release: &Arc<(Mutex<bool>, std::sync::Condvar)>,
) -> super::Work {
    let (started, tag, release) = (started.clone(), tag.to_owned(), Arc::clone(release));
    Box::new(move || {
        let _ = started.send(tag);
        let (m, c) = &*release;
        let mut open = m.lock().unwrap();
        while !*open {
            open = c.wait(open).unwrap();
        }
    })
}

fn open(release: &Arc<(Mutex<bool>, std::sync::Condvar)>) {
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
}

/// A gate that opens when dropped, so a failed assertion cannot leave a
/// worker blocked and hang the pool's drop.
struct Gate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl std::ops::Deref for Gate {
    type Target = Arc<(Mutex<bool>, std::sync::Condvar)>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        open(&self.0);
    }
}

fn gate() -> Gate {
    Gate(Arc::new((Mutex::new(false), std::sync::Condvar::new())))
}

#[test]
fn a_tenant_never_runs_more_than_its_cap_and_does_not_starve_another() {
    let pool = Pool::new(4, 2, 64);
    let (tx, rx) = sync_channel(256);
    let g = gate();
    for n in 0..20 {
        pool.submit("busy", gated(&tx, &format!("busy-{n}"), &g));
    }
    // Two busy items start; the third waits although two workers are idle.
    let first: Vec<String> = (0..2).map(|_| rx.recv_timeout(WAIT).unwrap()).collect();
    assert!(first.iter().all(|t| t.starts_with("busy")));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    // Another tenant's single item gets a free worker at once.
    pool.submit("other", gated(&tx, "other", &g));
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), "other");
    open(&g);
}

#[test]
fn a_full_queue_skips_and_counts_without_running_the_item() {
    let pool = Pool::new(1, 1, 2);
    let (tx, rx) = sync_channel(256);
    let g = gate();
    pool.submit("t", gated(&tx, "running", &g));
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), "running");
    assert_eq!(pool.submit("t", gated(&tx, "q1", &g)), Submitted::Queued);
    assert_eq!(pool.submit("t", gated(&tx, "q2", &g)), Submitted::Queued);
    assert_eq!(pool.submit("t", gated(&tx, "q3", &g)), Submitted::Skipped);
    assert_eq!(pool.skipped(), 1);
    open(&g);
    let mut seen = vec![
        rx.recv_timeout(WAIT).unwrap(),
        rx.recv_timeout(WAIT).unwrap(),
    ];
    seen.sort();
    assert_eq!(seen, ["q1", "q2"]);
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn a_panicking_item_frees_its_slot() {
    let pool = Pool::new(1, 1, 8);
    pool.submit("t", Box::new(|| panic!("boom")));
    let (tx, rx) = sync_channel(1);
    pool.submit("t", Box::new(move || tx.send(()).unwrap()));
    rx.recv_timeout(WAIT).expect("the next item ran");
    assert_eq!(pool.skipped(), 0);
}

#[test]
fn stop_drops_waiting_items_and_joins() {
    let pool = Pool::new(1, 1, 8);
    let (tx, rx) = sync_channel(256);
    let g = gate();
    let ran = Arc::new(AtomicUsize::new(0));
    pool.submit("t", gated(&tx, "running", &g));
    rx.recv_timeout(WAIT).unwrap();
    let r = Arc::clone(&ran);
    pool.submit(
        "t",
        Box::new(move || {
            r.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let g2 = Arc::clone(&g);
    let stopper = std::thread::spawn(move || pool.stop());
    std::thread::sleep(Duration::from_millis(100));
    open(&g2);
    stopper.join().unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 0);
}
