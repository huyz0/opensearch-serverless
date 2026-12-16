//! Bounds every action the runner takes: a call that has not answered within
//! `serverless.ism.action_timeout_millis` is a failed step, so an action never
//! outlives its claim.
//!
//! The call runs on a thread of its own and is left to finish when it is not
//! waited for. Every action is idempotent, so a re-run after the failure is
//! safe; how many abandoned calls are still running is bounded, and past
//! the bound a new call is refused rather than started.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::backend::Backend;

/// The limit when the setting is zero or unset: five minutes, below the
/// step's claim.
pub const DEFAULT_MS: u64 = 5 * 60 * 1000;

/// The most calls left running after a timeout before new ones are refused.
pub const MAX_ABANDONED: usize = 16;

/// A [`Backend`] whose calls are bounded.
pub struct TimedBackend {
    inner: Arc<dyn Backend>,
    limit_ms: Arc<AtomicU64>,
    running: Arc<AtomicUsize>,
}

/// Counts a call while it runs on its thread.
struct Running(Arc<AtomicUsize>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl TimedBackend {
    /// Bounds the calls of `inner` by `limit_ms`, read at each call; zero is
    /// [`DEFAULT_MS`].
    #[must_use]
    pub fn new(inner: Arc<dyn Backend>, limit_ms: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            limit_ms,
            running: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// The limit in force.
    #[must_use]
    pub fn limit(&self) -> Duration {
        match self.limit_ms.load(Ordering::Relaxed) {
            0 => Duration::from_millis(DEFAULT_MS),
            ms => Duration::from_millis(ms),
        }
    }

    /// Calls that timed out and have not returned.
    #[must_use]
    pub fn abandoned(&self) -> usize {
        self.running.load(Ordering::Relaxed)
    }

    fn run(
        &self,
        what: &str,
        call: impl FnOnce(&dyn Backend) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let limit = self.limit();
        // Counted before the thread starts, so a burst cannot pass the cap.
        let before = self.running.fetch_add(1, Ordering::Relaxed);
        let running = Running(Arc::clone(&self.running));
        if before >= MAX_ABANDONED {
            return Err(format!(
                "{what} not started: {before} earlier actions are still running past their limit"
            ));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let inner = Arc::clone(&self.inner);
        let spawned = std::thread::Builder::new()
            .name("ism-action".to_owned())
            .spawn(move || {
                let _running = running;
                tx.send(call(&*inner)).ok();
            });
        if let Err(e) = spawned {
            return Err(format!("{what} not started: {e}"));
        }
        match rx.recv_timeout(limit) {
            Ok(done) => done,
            Err(_) => Err(format!("{what} timed out after {} ms", limit.as_millis())),
        }
    }
}

impl Backend for TimedBackend {
    fn set_read_only(&self, index: &str, on: bool) -> Result<(), String> {
        let index = index.to_owned();
        self.run("the block", move |b| b.set_read_only(&index, on))
    }

    fn set_closed(&self, index: &str, closed: bool) -> Result<(), String> {
        let index = index.to_owned();
        self.run("the blocks", move |b| b.set_closed(&index, closed))
    }

    fn set_replicas(&self, index: &str, n: u32) -> Result<(), String> {
        let index = index.to_owned();
        self.run("the replica count", move |b| b.set_replicas(&index, n))
    }

    fn delete(&self, index: &str) -> Result<(), String> {
        let index = index.to_owned();
        self.run("the delete", move |b| b.delete(&index))
    }

    fn set_alias(
        &self,
        index: &str,
        add: bool,
        alias: &str,
        write: Option<bool>,
    ) -> Result<(), String> {
        let (index, alias) = (index.to_owned(), alias.to_owned());
        self.run("the alias change", move |b| {
            b.set_alias(&index, add, &alias, write)
        })
    }

    fn rollover(&self, index: &str) -> Result<(), String> {
        let index = index.to_owned();
        self.run("the rollover", move |b| b.rollover(&index))
    }

    fn snapshot(&self, index: &str, repository: &str, name: &str) -> Result<(), String> {
        let (index, repository, name) = (index.to_owned(), repository.to_owned(), name.to_owned());
        self.run("the snapshot", move |b| {
            b.snapshot(&index, &repository, &name)
        })
    }

    fn notify(&self, channel: &str, text: &str) -> Result<(), String> {
        let (channel, text) = (channel.to_owned(), text.to_owned());
        self.run("the notification", move |b| b.notify(&channel, &text))
    }
}

#[cfg(test)]
#[path = "timed_tests.rs"]
mod tests;
