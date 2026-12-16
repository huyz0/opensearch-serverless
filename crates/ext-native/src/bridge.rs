//! How a library's call reaches the host that was given to it.
//!
//! A library calls the host table from the thread that runs it, with no
//! reference to any caller's data. So a call runs on a scoped thread whose
//! thread-local holds one end of a channel, and the calling thread serves
//! what arrives on the other end with the host it was given: the host is
//! borrowed for the call only and nothing outlives it. A library thread that
//! was not started by a call has no link and every operation it asks is denied.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, sync_channel};

use oss_ext::host::{Host, HostError};

/// One operation a library asked for.
pub(crate) struct Request {
    pub(crate) op: String,
    pub(crate) input: Vec<u8>,
    pub(crate) max_out: usize,
}

type Answer = Result<Vec<u8>, HostError>;

struct Link {
    /// Hands a request to the thread serving this call; false when nothing
    /// serves it any more.
    ask: Box<dyn Fn(Request) -> bool>,
    answers: Receiver<Answer>,
}

thread_local! {
    static LINK: RefCell<Option<Link>> = const { RefCell::new(None) };
}

/// Asks the host of the call this thread is serving to run `op`.
pub fn ask(op: String, input: Vec<u8>, max_out: usize) -> Result<Vec<u8>, HostError> {
    LINK.with(|link| {
        let link = link.borrow();
        let Some(link) = link.as_ref() else {
            return Err(HostError::Denied);
        };
        if !(link.ask)(Request { op, input, max_out }) {
            return Err(HostError::Unavailable);
        }
        link.answers.recv().map_err(|_| HostError::Unavailable)?
    })
}

/// Runs `work` on a scoped thread linked to `host`, serving its requests on
/// this one. `None` when `work` panicked.
pub fn run_with<R: Send>(host: &dyn Host, work: impl FnOnce() -> R + Send) -> Option<R> {
    let (ask, requests) = sync_channel::<Request>(0);
    let (reply, answers) = sync_channel::<Answer>(1);
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let ask = Box::new(move |r| ask.send(r).is_ok());
            LINK.with(|link| *link.borrow_mut() = Some(Link { ask, answers }));
            let out = work();
            LINK.with(|link| *link.borrow_mut() = None);
            out
        });
        // The worker's link drops with its thread-local, which ends this loop.
        while let Ok(r) = requests.recv() {
            if reply.send(host.call(&r.op, &r.input, r.max_out)).is_err() {
                break;
            }
        }
        worker.join().ok()
    })
}

/// How a call bounded by a deadline ended.
#[derive(Debug)]
pub enum Bounded<R> {
    /// It returned.
    Done(R),
    /// It panicked.
    Panicked,
    /// It was still running at the deadline; its thread is left running.
    Late,
}

/// One call's work, run on a worker thread.
type Job = Box<dyn FnOnce() + Send>;

/// The most idle workers kept for the next call.
const MAX_IDLE_WORKERS: usize = 8;

/// How long an idle worker waits for a call before its thread ends, so a
/// node that stops calling plugins holds no thread.
const WORKER_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// The idle workers' mailboxes, most recently idle last.
static IDLE: std::sync::Mutex<Vec<std::sync::mpsc::SyncSender<Job>>> =
    std::sync::Mutex::new(Vec::new());

/// Runs `job` on an idle worker, or on a new one when none is idle. False
/// when no thread could be started.
fn dispatch(mut job: Job) -> bool {
    loop {
        let idle = IDLE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
        let Some(mailbox) = idle else { break };
        match mailbox.send(job) {
            Ok(()) => return true,
            // The worker's thread ended while it was listed: try the next.
            Err(std::sync::mpsc::SendError(back)) => job = back,
        }
    }
    let (mailbox, inbox) = sync_channel::<Job>(1);
    let spawned = std::thread::Builder::new()
        .name("oss-plugin-call".to_owned())
        .spawn(move || work_loop(job, &mailbox, &inbox));
    spawned.is_ok()
}

/// A worker thread: runs `job`, lists itself as idle, and waits for the next.
/// A job still running past its deadline keeps its thread, which lists
/// itself when it finally returns.
fn work_loop(mut job: Job, mailbox: &std::sync::mpsc::SyncSender<Job>, inbox: &Receiver<Job>) {
    loop {
        job();
        {
            let mut idle = IDLE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if idle.len() >= MAX_IDLE_WORKERS {
                return;
            }
            idle.push(mailbox.clone());
        }
        match inbox.recv_timeout(WORKER_IDLE) {
            Ok(next) => job = next,
            Err(_) => return,
        }
    }
}

/// What a bounded call's thread sends: a host request, or that it finished.
enum Message<R> {
    Ask(Request),
    Done(R),
}

/// Runs `work` on a thread of its own linked to `host`, serving its host
/// requests on this one until it returns or `deadline` passes. Past the
/// deadline this thread stops waiting and the work's thread is left running:
/// a hung thread cannot be stopped soundly. Its later host requests are
/// answered unavailable, since nothing serves them. No other thread runs and
/// no timer is kept: the wait is this thread's own.
pub fn run_bounded<R: Send + 'static>(
    host: &dyn Host,
    deadline: std::time::Duration,
    work: impl FnOnce() -> R + Send + 'static,
) -> Bounded<R> {
    let (ask, requests) = sync_channel::<Message<R>>(0);
    let (reply, answers) = sync_channel::<Answer>(1);
    let done = ask.clone();
    let job: Job = Box::new(move || {
        let ask = Box::new(move |r| ask.send(Message::Ask(r)).is_ok());
        LINK.with(|link| *link.borrow_mut() = Some(Link { ask, answers }));
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        LINK.with(|link| *link.borrow_mut() = None);
        if let Ok(out) = out {
            let _ = done.send(Message::Done(out));
        }
    });
    if !dispatch(job) {
        return Bounded::Panicked;
    }
    let until = std::time::Instant::now()
        .checked_add(deadline)
        .unwrap_or_else(std::time::Instant::now);
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        match requests.recv_timeout(left) {
            Ok(Message::Ask(r)) => {
                if reply.send(host.call(&r.op, &r.input, r.max_out)).is_err() {
                    return Bounded::Panicked;
                }
            }
            Ok(Message::Done(out)) => return Bounded::Done(out),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Bounded::Late,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Bounded::Panicked,
        }
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use oss_ext::host::NoHost;
    use std::time::Duration;

    fn thread_of_call() -> std::thread::ThreadId {
        match run_bounded(&NoHost, Duration::from_secs(5), || {
            std::thread::current().id()
        }) {
            Bounded::Done(id) => id,
            _ => panic!("the call did not finish"),
        }
    }

    #[test]
    fn a_finished_call_leaves_its_thread_for_the_next() {
        // A worker lists itself idle just after it reports its result, and
        // other tests take idle workers from the same list, so the call after
        // the first need not land on the first's thread. Calls that never
        // reused a thread would never repeat one; a repeat is the reuse.
        let mut seen = std::collections::HashSet::new();
        let reused = (0..200).any(|_| !seen.insert(thread_of_call()));
        assert!(reused, "no call ran on a thread an earlier call used");
    }

    #[test]
    fn a_late_call_keeps_its_thread_and_the_next_call_still_runs() {
        let late = run_bounded(&NoHost, Duration::from_millis(50), || {
            std::thread::sleep(Duration::from_millis(400));
        });
        assert!(matches!(late, Bounded::Late));
        let after = run_bounded(&NoHost, Duration::from_secs(5), || 7);
        assert!(matches!(after, Bounded::Done(7)));
    }

    #[test]
    fn a_panic_ends_the_call_and_the_thread_serves_again() {
        let out = run_bounded(&NoHost, Duration::from_secs(5), || -> u8 { panic!("boom") });
        assert!(matches!(out, Bounded::Panicked));
        assert!(matches!(
            run_bounded(&NoHost, Duration::from_secs(5), || 1),
            Bounded::Done(1)
        ));
    }
}
