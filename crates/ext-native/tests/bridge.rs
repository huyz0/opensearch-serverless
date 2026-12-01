//! The bridge (docs/specs/plugin-system, slice 5): a call's host is reached
//! only from the thread that call started, and only for the call.

use std::sync::Mutex;

use oss_ext::host::{Host, HostError};
use oss_ext_native::bridge::{ask, run_with};

struct Recorder(Mutex<Vec<(String, Vec<u8>, usize)>>);

impl Host for Recorder {
    fn call(&self, op: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, HostError> {
        self.0
            .lock()
            .expect("log")
            .push((op.to_owned(), input.to_vec(), max_out));
        if op == "refuse" {
            return Err(HostError::Budget);
        }
        Ok([b"ok:", input].concat())
    }
}

#[test]
fn a_thread_that_no_call_started_is_denied() {
    assert_eq!(ask("x".into(), vec![], 8), Err(HostError::Denied));
}

#[test]
fn the_work_asks_the_host_of_its_call_and_gets_the_answer_or_the_refusal() {
    let host = Recorder(Mutex::new(Vec::new()));
    let out = run_with(&host, || {
        (
            ask("a".into(), b"1".to_vec(), 16),
            ask("refuse".into(), vec![], 4),
        )
    })
    .expect("ran");
    assert_eq!(out.0, Ok(b"ok:1".to_vec()));
    assert_eq!(out.1, Err(HostError::Budget));
    assert_eq!(
        host.0.lock().expect("log").as_slice(),
        [
            ("a".to_owned(), b"1".to_vec(), 16),
            ("refuse".to_owned(), vec![], 4)
        ]
    );
}

#[test]
fn a_thread_the_work_starts_has_no_link_and_the_link_ends_with_the_call() {
    let host = Recorder(Mutex::new(Vec::new()));
    let inner = run_with(&host, || {
        std::thread::spawn(|| ask("x".into(), vec![], 4))
            .join()
            .expect("joined")
    })
    .expect("ran");
    assert_eq!(inner, Err(HostError::Denied));
    assert!(host.0.lock().expect("log").is_empty());
    // The next call on the same host is served afresh.
    assert_eq!(
        run_with(&host, || ask("again".into(), vec![], 8)).expect("ran"),
        Ok(b"ok:".to_vec())
    );
}

#[test]
fn work_that_panics_is_none_and_the_host_keeps_serving() {
    let host = Recorder(Mutex::new(Vec::new()));
    assert!(run_with(&host, || panic!("the library broke")).is_none());
    assert_eq!(run_with(&host, || 7), Some(7));
}

mod bounded {
    use std::sync::Mutex;
    use std::sync::mpsc::sync_channel;
    use std::time::{Duration, Instant};

    use oss_ext::host::HostError;
    use oss_ext_native::bridge::{Bounded, ask, run_bounded};

    use super::Recorder;

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn a_bounded_call_asks_its_host_and_returns_its_answer() {
        let host = Recorder(Mutex::new(Vec::new()));
        let out = run_bounded(&host, LONG, || ask("a".into(), b"1".to_vec(), 16));
        assert!(
            matches!(out, Bounded::Done(Ok(ref v)) if v == b"ok:1"),
            "{out:?}"
        );
        assert_eq!(host.0.lock().expect("log").len(), 1);
    }

    #[test]
    fn a_bounded_call_that_panics_is_panicked() {
        let host = Recorder(Mutex::new(Vec::new()));
        let out: Bounded<()> = run_bounded(&host, LONG, || panic!("on purpose"));
        assert!(matches!(out, Bounded::Panicked), "{out:?}");
    }

    #[test]
    fn a_call_past_its_deadline_is_late_and_its_later_host_requests_are_unavailable() {
        let host = Recorder(Mutex::new(Vec::new()));
        let (release_tx, release) = sync_channel::<()>(1);
        let (seen_tx, seen) = sync_channel(1);
        let started = Instant::now();
        let out = run_bounded(&host, Duration::from_millis(100), move || {
            let _ = release.recv();
            let _ = seen_tx.send(ask("late".into(), vec![], 8));
        });
        let took = started.elapsed();
        assert!(matches!(out, Bounded::Late), "{out:?}");
        assert!(
            took >= Duration::from_millis(100) && took < Duration::from_secs(2),
            "{took:?}"
        );
        // The left thread runs on; what it asks now reaches no host.
        release_tx.send(()).expect("release");
        assert_eq!(
            seen.recv_timeout(LONG).expect("asked"),
            Err(HostError::Unavailable)
        );
        assert!(
            host.0.lock().expect("log").is_empty(),
            "the host was not reached"
        );
    }
}
