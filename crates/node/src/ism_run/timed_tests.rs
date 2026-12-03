use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::*;

/// A backend whose calls wait until `release` is set or `hold` passes.
struct Slow {
    hold: Duration,
    release: Arc<AtomicBool>,
    calls: Mutex<Vec<String>>,
}

impl Slow {
    fn wait(&self, what: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push(what.to_owned());
        let end = Instant::now().checked_add(self.hold).unwrap();
        while Instant::now() < end && !self.release.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }
}

impl Backend for Slow {
    fn set_read_only(&self, index: &str, _: bool) -> Result<(), String> {
        self.wait(index)
    }
    fn set_replicas(&self, index: &str, _: u32) -> Result<(), String> {
        self.wait(index)
    }
    fn delete(&self, index: &str) -> Result<(), String> {
        self.wait(index)
    }
    fn set_alias(&self, index: &str, _: bool, _: &str, _: Option<bool>) -> Result<(), String> {
        self.wait(index)
    }
    fn rollover(&self, index: &str) -> Result<(), String> {
        self.wait(index)
    }
    fn snapshot(&self, index: &str, _: &str, _: &str) -> Result<(), String> {
        self.wait(index)
    }
    fn notify(&self, channel: &str, _: &str) -> Result<(), String> {
        self.wait(channel)
    }
}

fn timed(hold_ms: u64, limit_ms: u64) -> (TimedBackend, Arc<Slow>, Arc<AtomicBool>) {
    let release = Arc::new(AtomicBool::new(false));
    let slow = Arc::new(Slow {
        hold: Duration::from_millis(hold_ms),
        release: Arc::clone(&release),
        calls: Mutex::default(),
    });
    let limit = Arc::new(AtomicU64::new(limit_ms));
    (
        TimedBackend::new(Arc::clone(&slow) as Arc<dyn Backend>, limit),
        slow,
        release,
    )
}

#[test]
fn a_call_inside_the_limit_returns_its_own_result() {
    let (backend, slow, _) = timed(5, 2_000);
    assert_eq!(backend.delete("logs"), Ok(()));
    assert_eq!(*slow.calls.lock().unwrap(), ["logs"]);
}

#[test]
fn a_call_past_the_limit_is_a_failure_naming_the_limit() {
    let (backend, _, release) = timed(60_000, 30);
    let started = Instant::now();
    let err = backend.rollover("logs").unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5), "{err}");
    assert!(err.contains("timed out"), "{err}");
    assert!(err.contains("30"), "{err}");
    release.store(true, Ordering::Relaxed);
}

#[test]
fn every_kind_of_call_is_bounded() {
    let (backend, _, release) = timed(60_000, 20);
    for result in [
        backend.set_read_only("a", true),
        backend.set_replicas("a", 0),
        backend.delete("a"),
        backend.set_alias("a", true, "x", None),
        backend.rollover("a"),
        backend.snapshot("a", "r", "n"),
        backend.notify("c", "t"),
    ] {
        assert!(result.unwrap_err().contains("timed out"));
    }
    release.store(true, Ordering::Relaxed);
}

#[test]
fn calls_left_running_are_counted_and_past_the_cap_new_ones_are_refused() {
    let (backend, slow, release) = timed(60_000, 10);
    for _ in 0..MAX_ABANDONED {
        assert!(backend.delete("a").unwrap_err().contains("timed out"));
    }
    let calls = slow.calls.lock().unwrap().len();
    let err = backend.delete("a").unwrap_err();
    assert!(err.contains("still running"), "{err}");
    assert_eq!(slow.calls.lock().unwrap().len(), calls, "not started");
    // once they finish, calls are taken again
    release.store(true, Ordering::Relaxed);
    let end = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    while backend.abandoned() > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(backend.abandoned(), 0);
    release.store(false, Ordering::Relaxed);
    let (fresh, _, _) = timed(1, 2_000);
    assert_eq!(fresh.delete("a"), Ok(()));
}

#[test]
fn a_zero_limit_means_the_default() {
    let (backend, _, _) = timed(1, 0);
    assert_eq!(backend.limit(), Duration::from_millis(DEFAULT_MS));
}
