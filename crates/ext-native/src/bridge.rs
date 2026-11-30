//! How a library's call reaches the host that was given to it.
//!
//! A library calls the host table from the thread that runs it, with no
//! reference to any caller's data. So a call runs on a scoped thread whose
//! thread-local holds one end of a channel, and the calling thread serves
//! what arrives on the other end with the host it was given: the host is
//! borrowed for the call only and nothing outlives it. A library thread that
//! was not started by a call has no link and every operation it asks is denied.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use oss_ext::host::{Host, HostError};

/// One operation a library asked for.
pub(crate) struct Request {
    pub(crate) op: String,
    pub(crate) input: Vec<u8>,
    pub(crate) max_out: usize,
}

type Answer = Result<Vec<u8>, HostError>;

struct Link {
    ask: SyncSender<Request>,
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
        link.ask
            .send(Request { op, input, max_out })
            .map_err(|_| HostError::Unavailable)?;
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
