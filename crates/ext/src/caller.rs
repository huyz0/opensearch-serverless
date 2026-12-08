//! The `identity` and `log` operations of the host API (ADR 0197, cleanup
//! 6): who the call serves, and a bounded, rate-limited log line.
//!
//! `identity` answers the tenant the call serves, which the host takes from
//! the stored principal's name (ADR 0080 section 4, REST context refusals);
//! an empty answer is a call with no tenant. `log` takes one UTF-8 line of at
//! most [`MAX_LINE_BYTES`], cleaned of control characters, and at most
//! [`MAX_LINES_PER_SECOND`] lines a second for one plugin; the rest are
//! answered `Budget` and counted by nothing, so a chatty plugin costs a
//! counter increment, not a log.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::error::printable;
use crate::host::{Backend, HostError, Who};

/// The most bytes of one log line.
pub const MAX_LINE_BYTES: usize = 1024;

/// The most lines one plugin may log in one second.
pub const MAX_LINES_PER_SECOND: u32 = 20;

/// The most plugins whose rate window is held.
const MAX_PLUGINS: usize = 256;

/// The node's side of `log`.
pub trait LogSink: Send + Sync {
    /// Writes one line the plugin `plugin` logged. The line is already clean.
    fn line(&self, plugin: &str, line: &str);
}

/// Serves `identity` and `log` and hands every other operation to the
/// backend behind it.
pub struct CallerBackend {
    sink: Arc<dyn LogSink>,
    rest: Arc<dyn Backend>,
    now_ms: fn() -> u64,
    // ALLOC: at most MAX_PLUGINS entries of (second, lines this second).
    windows: Mutex<HashMap<String, (u64, u32)>>,
}

impl CallerBackend {
    /// A backend logging through `sink`, reading the clock from `now_ms`.
    pub fn new(sink: Arc<dyn LogSink>, rest: Arc<dyn Backend>, now_ms: fn() -> u64) -> Self {
        Self {
            sink,
            rest,
            now_ms,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `plugin` may log one more line now.
    fn admit(&self, plugin: &str) -> bool {
        let second = (self.now_ms)() / 1000;
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if windows.len() >= MAX_PLUGINS && !windows.contains_key(plugin) {
            windows.retain(|_, (s, _)| *s == second);
            if windows.len() >= MAX_PLUGINS {
                return false;
            }
        }
        // ALLOC: one entry for a plugin's first line.
        let entry = windows.entry(plugin.to_owned()).or_insert((second, 0));
        if entry.0 != second {
            *entry = (second, 0);
        }
        if entry.1 >= MAX_LINES_PER_SECOND {
            return false;
        }
        entry.1 = entry.1.saturating_add(1);
        true
    }
}

impl Backend for CallerBackend {
    fn supports(&self, capability: &crate::Capability) -> bool {
        matches!(
            capability,
            crate::Capability::Identity | crate::Capability::Log
        ) || self.rest.supports(capability)
    }

    fn call(&self, who: &Who<'_>, op: &str, input: &[u8]) -> Result<Vec<u8>, HostError> {
        match op {
            "identity" => Ok(who.tenant.as_bytes().to_vec()), // ALLOC: one tenant name.
            "log" => {
                if input.len() > MAX_LINE_BYTES {
                    return Err(HostError::TooLarge);
                }
                if !self.admit(who.plugin) {
                    return Err(HostError::Budget);
                }
                self.sink
                    .line(who.plugin, &printable(input, MAX_LINE_BYTES));
                Ok(Vec::new())
            }
            _ => self.rest.call(who, op, input),
        }
    }
}
