//! `GET /_tasks/{id}?wait_for_completion=true&timeout=`: the same read a
//! caller gets without waiting, repeated until the task has ended.
//!
//! The read is repeated on a schedule, every 100 ms at first and doubling to
//! once a second, so a wait makes no request to the store and a relayed one is
//! about 35 transport calls in 30 s. At most [`MAX_WAITERS`] waits are
//! held at once (a server worker each); one more is refused with 429. The
//! REST server has 128 workers by default, so the bound leaves half of them
//! for every other request; a smaller pool must lower it.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_rest::{Exception, RestError};

/// The waits a node holds at once.
pub(super) const MAX_WAITERS: usize = 64;

/// What `timeout` is when not given, as core's is.
pub(super) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The first pause between two reads, and the longest.
const FIRST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(1);

/// `serverless.tasks.wait.max` in seconds: the longest a wait may last.
static WAIT_MAX_SECS: AtomicU64 = AtomicU64::new(300);

/// Sets the longest a wait may last, from the node's settings at start.
pub fn set_wait_max_secs(seconds: u64) {
    WAIT_MAX_SECS.store(seconds.max(1), Ordering::Relaxed);
}

static WAITING: AtomicUsize = AtomicUsize::new(0);

/// A held wait slot, released when dropped.
struct Slot;

impl Slot {
    fn take() -> Result<Self, RestError> {
        let mut now = WAITING.load(Ordering::Relaxed);
        loop {
            if now >= MAX_WAITERS {
                return Err(RestError::simple(
                    429,
                    "this node is already holding as many waits for a task as it allows",
                ));
            }
            match WAITING.compare_exchange_weak(
                now,
                now.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(Self),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether a task's answer says it has ended. The body is `Tasks::get`'s,
/// which opens with `completed`; the REST test pins that end to end.
pub(super) fn ended(body: &str) -> bool {
    body.starts_with(r#"{"completed":true"#)
}

/// Reads with `read` until the task has ended, `timeout` (at most the node's
/// maximum) has passed, or the read is refused for any reason but 503, which
/// is retried: the owner may be restarting.
///
/// # Errors
///
/// 429 when the node holds its limit of waits; the refusal of `read`; 504
/// `timeout_exception` at the deadline.
pub(super) fn wait_for(
    id: &str,
    timeout: Duration,
    mut read: impl FnMut() -> Result<(u16, String), RestError>,
) -> Result<(u16, String), RestError> {
    Wait::start(timeout)?.until(id, || match read()? {
        (200, body) if !ended(&body) => Ok(None),
        result => Ok(Some(result)),
    })
}

/// A slot and deadline for waiting on the task registry.
pub(super) struct Wait {
    _slot: Slot,
    deadline: Instant,
}

impl Wait {
    /// Reserves the wait before cancellation changes the registry.
    pub(super) fn start(timeout: Duration) -> Result<Self, RestError> {
        let slot = Slot::take()?;
        let longest = Duration::from_secs(WAIT_MAX_SECS.load(Ordering::Relaxed));
        let deadline = Instant::now()
            .checked_add(timeout.min(longest))
            .unwrap_or_else(Instant::now);
        Ok(Self {
            _slot: slot,
            deadline,
        })
    }

    /// Checks for completion under this deadline and retries temporary refusals.
    pub(super) fn until<T>(
        self,
        id: &str,
        mut read: impl FnMut() -> Result<Option<T>, RestError>,
    ) -> Result<T, RestError> {
        let mut pause = FIRST;
        loop {
            let refused = match read() {
                Ok(Some(answer)) => return Ok(answer),
                Ok(None) => None,
                Err(error) if error.status() == 503 => Some(error),
                Err(error) => return Err(error),
            };
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(refused.unwrap_or_else(|| {
                    RestError::exception(
                        504,
                        Exception::new(
                            "timeout_exception",
                            // ALLOC: error path; one message.
                            format!("Timed out waiting for completion of [{id}]"),
                        ),
                    )
                }));
            }
            std::thread::sleep(pause.min(left));
            pause = pause.saturating_mul(2).min(LONGEST);
        }
    }
}

#[cfg(test)]
#[path = "tasks_wait_tests.rs"]
mod tests;
