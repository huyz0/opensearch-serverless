//! A TorchScript model's worker process (docs/adr/0096): spawned with an empty environment
//! but the loader path, spoken to in the frames of `oss_ml::torch_proto`, one forward pass at
//! a time with a bounded queue behind it, and killed and reaped when a call times out, the
//! worker breaks the protocol, or the model is dropped.

use std::io::{BufReader, Read};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_ml::torch::Forward;
use oss_ml::torch_proto::{Out, Request, Response, VERSION, read_response, write_request};

/// How long a worker may take to answer a forward pass.
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a worker may take to load its model: provisional, for a file of several GiB.
pub(super) const LOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The passes that may wait behind the one running; the next is refused.
const QUEUE: usize = 16;
/// How much of a worker's stderr is kept for its error text.
const STDERR_KEPT: usize = 4096;
/// The text of the refusal when the queue is full.
pub(super) const BUSY: &str = "the model is busy; too many predicts are waiting for it";

/// What is left of a worker once it has started.
struct Live {
    child: Child,
    stdin: ChildStdin,
    answers: Receiver<Result<Response, String>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// Set when the worker's stderr has closed.
    stderr_done: Arc<AtomicBool>,
}

/// Why a request got no answer.
enum Fault {
    /// The worker answered with an error and is still usable.
    Refused(String),
    /// The worker is gone, silent, or off protocol: it is killed.
    Broken(String),
}

impl Fault {
    fn text(self) -> String {
        match self {
            Fault::Refused(t) | Fault::Broken(t) => t,
        }
    }
}

impl Live {
    fn ask(&mut self, request: &Request, within: Duration) -> Result<Response, Fault> {
        write_request(&mut self.stdin, request)
            .map_err(|e| Fault::Broken(self.explain(&e.to_string())))?;
        match self.answers.recv_timeout(within) {
            Ok(Ok(Response::Err(text))) => Err(Fault::Refused(text)),
            Ok(Ok(other)) => Ok(other),
            Ok(Err(e)) => Err(Fault::Broken(self.explain(&e))),
            Err(RecvTimeoutError::Timeout) => {
                Err(Fault::Broken("the model worker took too long".to_owned()))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(Fault::Broken(self.explain("the model worker stopped")))
            }
        }
    }

    /// `what`, with whatever the worker last wrote to stderr.
    fn explain(&self, what: &str) -> String {
        // A worker that has just ended has its last words still on the way.
        for _ in 0..20 {
            let empty = self
                .stderr
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty();
            if !empty || self.stderr_done.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let said = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let said = String::from_utf8_lossy(&said);
        let said = said.trim();
        if said.is_empty() {
            what.to_owned()
        } else {
            // ALLOC: error path; one message of at most STDERR_KEPT bytes.
            format!("{what}: {said}")
        }
    }

    fn kill(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// One TorchScript model loaded in a worker process.
pub(super) struct Worker {
    live: Mutex<Option<Live>>,
    /// The passes running or waiting.
    pending: AtomicUsize,
    call_timeout: Duration,
}

impl Worker {
    /// Starts `command` as a worker, agrees the protocol version and has it load `module`.
    pub(super) fn start(
        mut command: Command,
        module: &std::path::Path,
        load_timeout: Duration,
        call_timeout: Duration,
    ) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("the model worker would not start: {e}"))?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            child.kill().ok();
            child.wait().ok();
            return Err("the model worker has no pipes".to_owned());
        };
        let kept = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&kept);
        let done = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&done);
        std::thread::Builder::new()
            .name("ml-torch-stderr".into())
            .spawn(move || {
                // ALLOC: one buffer a worker, STDERR_KEPT bytes at most.
                let mut buf = [0u8; 512];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut kept = keep.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = STDERR_KEPT.saturating_sub(kept.len());
                    kept.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
                }
                finished.store(true, Ordering::SeqCst);
            })
            .ok();
        // Answers come one a request, so a few places is all the reader ever needs.
        let (send, answers) = sync_channel(4);
        let reader = std::thread::Builder::new()
            .name("ml-torch-reader".into())
            .spawn(move || {
                let mut from = BufReader::new(stdout);
                loop {
                    let answer = read_response(&mut from).map_err(|e| e.to_string());
                    let stop = answer.is_err();
                    if send.send(answer).is_err() || stop {
                        break;
                    }
                }
            });
        let mut live = Live {
            child,
            stdin,
            answers,
            stderr: kept,
            stderr_done: done,
        };
        if reader.is_err() {
            live.kill();
            return Err("the model worker could not be read".to_owned());
        }
        let started = live
            .ask(&Request::Hello(VERSION), load_timeout)
            .map_err(Fault::text)
            .and_then(|r| match r {
                Response::Hello(v) if v == VERSION => Ok(()),
                _ => Err("the model worker speaks another protocol version".to_owned()),
            })
            .and_then(|()| {
                live.ask(
                    &Request::Load(module.to_string_lossy().into_owned()),
                    load_timeout,
                )
                .map_err(Fault::text)
            })
            .and_then(|r| match r {
                Response::Ok => Ok(()),
                _ => Err("the model worker answered a load with something else".to_owned()),
            });
        if let Err(e) = started {
            live.kill();
            return Err(e);
        }
        Ok(Self {
            live: Mutex::new(Some(live)),
            pending: AtomicUsize::new(0),
            call_timeout,
        })
    }
}

impl Forward for Worker {
    fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String> {
        if self.pending.fetch_add(1, Ordering::SeqCst) > QUEUE {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Err(BUSY.to_owned());
        }
        let answer = {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_mut() {
                None => Err("the model worker has stopped".to_owned()),
                // ALLOC: one copy of the inputs a pass, bounded by the frame bound.
                Some(live) => match live.ask(&Request::Forward(inputs.to_vec()), self.call_timeout)
                {
                    Ok(r) => Ok(r),
                    Err(Fault::Refused(text)) => Err(text),
                    Err(Fault::Broken(text)) => {
                        // A worker that did not answer in time or in form is not reused.
                        if let Some(mut dead) = guard.take() {
                            dead.kill();
                        }
                        Err(text)
                    }
                },
            }
        };
        self.pending.fetch_sub(1, Ordering::SeqCst);
        match answer? {
            Response::Outputs(outs) => Ok(outs),
            _ => Err("the model worker answered a forward with something else".to_owned()),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut live) = self
            .live
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            live.kill();
        }
    }
}

#[cfg(test)]
mod tests;
