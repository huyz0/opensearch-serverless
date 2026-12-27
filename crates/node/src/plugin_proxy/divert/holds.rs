//! Whether the stock cluster holds a name, asked before a write to a name
//! the catalog does not hold is placed: a `HEAD /<name>` carrying the
//! client's credentials. Only Java's `200` sends the write there, and only
//! its `404` serves it here, so an auto-create makes an unlisted index and
//! never an index on Java (ADR 0218 section 9). Any other answer refuses
//! the write: Java's `401` or `403` as Java's own judgement, anything else
//! or no answer as unavailable. Guessing either way would create an index
//! on Java, or a local one shadowing Java's.
//!
//! A `200` or `404` is kept for one window and for the origin it came from,
//! so a busy writer asks once a window a node, not once a request, and a
//! changed upstream is asked afresh. Questions in flight are bounded.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The most answers kept; past it, they are all dropped.
pub(crate) const MAX_KEPT: usize = 4_096;

/// What the stock cluster says of a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Says {
    /// `200`: an index, alias or data stream has it.
    Holds,
    /// `404`: nothing has it.
    Lacks,
    /// `401` or `403`: Java would not say, to these credentials.
    Denied(u16),
    /// Anything else, or no answer.
    Unsure,
}

/// Where a write goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// To the stock cluster.
    There,
    /// Here.
    Here,
    /// Refused with Java's status.
    Denied(u16),
    /// Refused as unavailable: Java gave no answer that places it.
    Unknown,
    /// Refused: too many questions in flight.
    Busy,
}

/// One `HEAD /<name>` to the stock cluster.
pub(crate) trait Ask: Send + Sync {
    /// Java's answer for `name`, asked with `authorization`.
    fn ask(&self, name: &str, authorization: Option<&str>) -> Says;

    /// Whether the stock cluster runs the security plugin, or `None` when
    /// it did not say.
    fn secured(&self) -> Option<bool>;
}

/// Java's answers, kept for a window.
pub(crate) struct Holds {
    ask: Box<dyn Ask>,
    window: Duration,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    /// Each name's answer, when it was given, and the origin generation it
    /// came from.
    kept: Mutex<HashMap<String, (bool, Instant, u64)>>,
    asking: AtomicUsize,
    /// The last look at Java's plugins: whether it runs the security
    /// plugin (`None`: it did not say), when, and the origin generation
    /// asked.
    secured: Mutex<Option<(Option<bool>, Instant, u64)>>,
    /// Whether a look is in flight: one at a time a node.
    looking: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Holds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Holds")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl Holds {
    /// Answers asked through `ask`, each kept for `window` by `now`.
    pub(crate) fn new(
        ask: Box<dyn Ask>,
        window: Duration,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            ask,
            window,
            now,
            kept: Mutex::default(),
            asking: AtomicUsize::new(0),
            secured: Mutex::new(None),
            looking: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Whether the stock cluster of origin generation `origin` runs the
    /// security plugin, from a look at most `period` old; `None` when Java
    /// did not say, which is kept for one window, or while another look is
    /// in flight: one look at a time, so a burst of creates against a
    /// stock cluster that does not answer holds one request, not each.
    pub(crate) fn secured(&self, origin: u64, period: Duration) -> Option<bool> {
        let now = (self.now)();
        if let Some((secured, at, from)) =
            *self.secured.lock().unwrap_or_else(PoisonError::into_inner)
        {
            let trusted = if secured.is_some() {
                period
            } else {
                self.window
            };
            if from == origin && now.saturating_duration_since(at) < trusted {
                return secured;
            }
        }
        if self
            .looking
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let secured = self.ask.secured();
        *self.secured.lock().unwrap_or_else(PoisonError::into_inner) = Some((secured, now, origin));
        self.looking.store(false, Ordering::Release);
        secured
    }

    /// Where a write to `name` goes, asked of the origin numbered `origin`
    /// with `authorization`, at most `max_asking` questions in flight.
    pub(crate) fn place(
        &self,
        name: &str,
        authorization: Option<&str>,
        origin: u64,
        max_asking: usize,
    ) -> Place {
        let now = (self.now)();
        {
            let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((holds, at, from)) = kept.get(name)
                && *from == origin
                && now.saturating_duration_since(*at) < self.window
            {
                return if *holds { Place::There } else { Place::Here };
            }
        }
        let asking = self
            .asking
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max_asking.max(1)).then(|| n.saturating_add(1))
            });
        if asking.is_err() {
            return Place::Busy;
        }
        let says = self.ask.ask(name, authorization);
        self.asking.fetch_sub(1, Ordering::AcqRel);
        let holds = match says {
            Says::Holds => true,
            Says::Lacks => false,
            Says::Denied(status) => return Place::Denied(status),
            Says::Unsure => return Place::Unknown,
        };
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() >= MAX_KEPT {
            kept.clear();
        }
        // ALLOC: one answer a name asked, at most MAX_KEPT.
        kept.insert(name.to_owned(), (holds, now, origin));
        if holds { Place::There } else { Place::Here }
    }
}

#[cfg(test)]
#[path = "holds_tests.rs"]
mod tests;
