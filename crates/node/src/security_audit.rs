//! The security audit log: events the guard and the authorizer raise go into
//! a bounded queue, and one thread writes them as JSON lines to the sink.
//! A full queue drops the event and counts it, so a request never waits on
//! the sink and nothing reaches the object store
//! ([ADR 0098](../../../docs/adr/0098-audit-events-go-to-a-bounded-queue-and-a-local-sink.md)).

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use crate::security_setting::{AuditSettings, Category};

/// The longest a line is; a longer one has its path and user cut.
const FIELD_BYTES: usize = 256;

/// The most bytes of token roles a line carries, past which the list is cut.
const ROLES_BYTES: usize = 1024;

/// What the queue holds.
type Line = String;

/// The audit log a node writes.
pub struct Audit {
    settings: AuditSettings,
    queue: Option<SyncSender<Line>>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

/// One event, as the hook saw it.
pub struct Event<'a> {
    /// What happened.
    pub category: Category,
    /// The user the request acted as or presented, when known.
    pub user: Option<&'a str>,
    /// The roles a token carried, when it carried any.
    pub roles: Option<&'a [String]>,
    /// The method, `?` when this server does not know it.
    pub method: &'a str,
    /// The request path.
    pub path: &'a str,
    /// The route's pattern, when the request found one.
    pub pattern: Option<&'a str>,
    /// The refusal's status, when the request was refused.
    pub status: Option<u16>,
    /// How the caller was authenticated, when the event says it (`certificate`).
    pub source: Option<&'a str>,
}

fn cut(text: &str) -> &str {
    if text.len() <= FIELD_BYTES {
        return text;
    }
    let mut end = FIELD_BYTES;
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    &text[..end]
}

fn quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in cut(text).chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Audit {
    /// An audit log writing to `sink` (standard error or the file the
    /// settings name when none is given), and the thread that drains it.
    ///
    /// # Errors
    ///
    /// The file cannot be opened for append.
    pub fn start(
        settings: AuditSettings,
        sink: Option<Box<dyn Write + Send>>,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        let written = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let queue = if settings.any() {
            let mut out: Box<dyn Write + Send> = match (sink, &settings.file) {
                (Some(sink), _) => sink,
                (None, Some(path)) => Box::new(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .map_err(|e| format!("OSS_SECURITY_AUDIT_FILE [{path}]: {e}"))?,
                ),
                (None, None) => Box::new(std::io::stderr()),
            };
            // ALLOC: the queue holds at most `settings.queue` lines of at most about 2 KiB each (fields cut at 256 bytes, roles at 1 KiB).
            let (tx, rx) = sync_channel::<Line>(settings.queue);
            let (count, lost) = (Arc::clone(&written), Arc::clone(&dropped));
            std::thread::Builder::new()
                .name("security-audit".to_owned())
                .spawn(move || {
                    while let Ok(line) = rx.recv() {
                        if out.write_all(line.as_bytes()).is_ok() && out.flush().is_ok() {
                            count.fetch_add(1, Ordering::Relaxed);
                        } else {
                            // A line the sink refused is lost, and counted as dropped.
                            lost.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
                .map_err(|e| format!("the audit thread: {e}"))?;
            Some(tx)
        } else {
            None
        };
        Ok(Arc::new(Self {
            settings,
            queue,
            dropped,
            written,
            clock,
        }))
    }

    /// The node's audit log: `settings`, written now by wall clock.
    ///
    /// # Errors
    ///
    /// The file cannot be opened for append.
    pub fn for_node(settings: AuditSettings) -> Result<Arc<Self>, String> {
        Self::start(settings, None, Box::new(wall_millis))
    }

    /// Whether `category` is recorded.
    #[must_use]
    pub fn enabled(&self, category: Category) -> bool {
        self.queue.is_some() && self.settings.enabled(category)
    }

    /// Records `event` when its category is enabled; drops and counts it
    /// when the queue is full.
    pub fn record(&self, event: &Event<'_>) {
        let Some(queue) = &self.queue else {
            return;
        };
        if !self.settings.enabled(event.category) {
            return;
        }
        // ALLOC: one line, at most the cut fields plus fixed text.
        let mut line = String::with_capacity(256);
        line.push_str("{\"audit_category\":\"");
        line.push_str(event.category.name());
        line.push_str("\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_request_effective_user\":");
        quoted(&mut line, event.user.unwrap_or(""));
        if let Some(roles) = event.roles {
            line.push_str(",\"audit_trace_roles\":[");
            let start = line.len();
            for (i, role) in roles.iter().enumerate() {
                // The roles a token carries are the holder's: the list is cut at a byte bound.
                if line.len().saturating_sub(start) > ROLES_BYTES {
                    break;
                }
                if i > 0 {
                    line.push(',');
                }
                quoted(&mut line, role);
            }
            line.push(']');
        }
        line.push_str(",\"audit_request_method\":");
        quoted(&mut line, event.method);
        line.push_str(",\"audit_rest_request_path\":");
        quoted(&mut line, event.path);
        if let Some(pattern) = event.pattern {
            line.push_str(",\"audit_request_route\":");
            quoted(&mut line, pattern);
        }
        if let Some(source) = event.source {
            line.push_str(",\"audit_request_auth_source\":");
            quoted(&mut line, source);
        }
        if let Some(status) = event.status {
            line.push_str(",\"audit_request_status\":");
            line.push_str(&status.to_string());
        }
        line.push_str("}\n");
        match queue.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The effective configuration, as `GET /audit` answers it.
    #[must_use]
    pub fn describe(&self) -> String {
        let names: Vec<String> = self
            .settings
            .names()
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect();
        let sink = match &self.settings.file {
            Some(_) => "file",
            None => "stderr",
        };
        format!(
            "{{\"enabled\":{},\"categories\":[{}],\"sink\":\"{sink}\",\"queue\":{},\"dropped\":{},\"written\":{}}}",
            self.queue.is_some(),
            names.join(","),
            self.settings.queue,
            self.dropped.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
        )
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Milliseconds since the Unix epoch, zero before it.
fn wall_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A sink that appends to a shared buffer, for tests.
pub struct Shared(pub Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
