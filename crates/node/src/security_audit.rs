//! The security audit log: events the guard and the authorizer raise go into
//! a bounded queue, and one thread writes them as JSON lines to the sink.
//! A full queue drops the event and counts it, so a request never waits on
//! the sink and nothing reaches the object store
//! ([ADR 0098](../../../docs/adr/0098-audit-events-go-to-a-bounded-queue-and-a-local-sink.md)).

use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

pub mod compliance;
pub mod index_sink;
pub mod internal;
pub mod reads;
mod reload;
pub mod writes;

pub use reload::Reload;
pub mod webhook;

use crate::security_runtime::SecurityRuntime;
use crate::security_setting::{AuditSettings, Category};
use crate::security_state::SecurityState;
use index_sink::{Counters, Pending, Slot};

/// The longest a line is; a longer one has its path and user cut.
const FIELD_BYTES: usize = 256;

/// The most bytes of token roles a line carries, past which the list is cut.
const ROLES_BYTES: usize = 1024;

/// What the queue holds: whether the line is a compliance event, and the line.
type Line = (bool, String);

/// The audit log a node writes.
pub struct Audit {
    settings: AuditSettings,
    queue: Option<SyncSender<Line>>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    /// Compliance lines waiting in the log queue; they may fill half of it.
    compliance_queued: Arc<AtomicUsize>,
    /// Lines waiting in the log queue, held to [`Audit::limit`].
    pending: Arc<AtomicUsize>,
    /// Whether the external configuration event was raised in this process.
    external_raised: std::sync::atomic::AtomicBool,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    /// The stored audit configuration and the settings that pick sinks, when
    /// the node keeps its configuration in the object store.
    stored: Option<(Arc<SecurityState>, Arc<SecurityRuntime>)>,
    /// The index sink's queue, its sink and its counters.
    index: Option<(SyncSender<Pending>, Slot, Arc<Counters>)>,
    /// The webhook's queue and counters.
    hook: Option<(SyncSender<Pending>, Arc<webhook::Counters>)>,
}

impl std::fmt::Debug for Audit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audit").finish_non_exhaustive()
    }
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
    /// The client's address, when the edge vouched for one.
    pub remote: Option<std::net::IpAddr>,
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
        Self::start_with(settings, sink, clock, None)
    }

    /// As [`Audit::start`], and with `stored` the configuration is read from
    /// the node's stored audit document and the sinks its settings name.
    ///
    /// # Errors
    ///
    /// The file cannot be opened for append.
    pub fn start_with(
        settings: AuditSettings,
        sink: Option<Box<dyn Write + Send>>,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
        stored: Option<(Arc<SecurityState>, Arc<SecurityRuntime>)>,
    ) -> Result<Arc<Self>, String> {
        let written = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let compliance_queued = Arc::new(AtomicUsize::new(0));
        let pending = Arc::new(AtomicUsize::new(0));
        let queue = if settings.any() || stored.is_some() {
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
            // ALLOC: the queue holds at most `MAX_QUEUE` lines of at most about 2 KiB each (fields cut at 256 bytes, roles at 1 KiB); `pending` holds it to the queue size in force.
            let (tx, rx) = sync_channel::<Line>(crate::security_setting::MAX_QUEUE);
            let waiting = Arc::clone(&pending);
            let (count, lost) = (Arc::clone(&written), Arc::clone(&dropped));
            let queued = Arc::clone(&compliance_queued);
            std::thread::Builder::new()
                .name("security-audit".to_owned())
                .spawn(move || {
                    while let Ok((compliance, line)) = rx.recv() {
                        waiting.fetch_sub(1, Ordering::Relaxed);
                        if compliance {
                            queued.fetch_sub(1, Ordering::Relaxed);
                        }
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
        let (index, hook) = match &stored {
            Some((_, runtime)) => (
                Some(Self::spawn_index(runtime)?),
                Some(Self::spawn_webhook(runtime)?),
            ),
            None => (None, None),
        };
        Ok(Arc::new(Self {
            settings,
            queue,
            dropped,
            written,
            compliance_queued,
            pending,
            external_raised: std::sync::atomic::AtomicBool::new(false),
            clock,
            stored,
            index,
            hook,
        }))
    }

    fn spawn_index(
        runtime: &Arc<SecurityRuntime>,
    ) -> Result<(SyncSender<Pending>, Slot, Arc<Counters>), String> {
        // ALLOC: the queue holds at most DEFAULT_QUEUE lines of about 2 KiB.
        let (tx, rx) = sync_channel::<Pending>(crate::security_setting::DEFAULT_QUEUE);
        let slot = Slot::default();
        let counters = Arc::new(Counters::default());
        let (thread_slot, thread_counters, runtime) = (
            Arc::clone(&slot),
            Arc::clone(&counters),
            Arc::clone(runtime),
        );
        std::thread::Builder::new()
            .name("security-audit-index".to_owned())
            .spawn(move || {
                index_sink::run(&rx, &thread_slot, &wall_millis, &runtime, &thread_counters);
            })
            .map_err(|e| format!("the audit index thread: {e}"))?;
        Ok((tx, slot, counters))
    }

    fn spawn_webhook(
        runtime: &Arc<SecurityRuntime>,
    ) -> Result<(SyncSender<Pending>, Arc<webhook::Counters>), String> {
        // ALLOC: the queue holds at most DEFAULT_QUEUE lines of about 2 KiB.
        let (tx, rx) = sync_channel::<Pending>(crate::security_setting::DEFAULT_QUEUE);
        let counters = Arc::new(webhook::Counters::default());
        let (thread_counters, runtime) = (Arc::clone(&counters), Arc::clone(runtime));
        std::thread::Builder::new()
            .name("security-audit-webhook".to_owned())
            .spawn(move || webhook::run(&rx, &runtime, &wall_millis, &thread_counters))
            .map_err(|e| format!("the audit webhook thread: {e}"))?;
        Ok((tx, counters))
    }

    /// Gives the index sink the node's way to index documents. Until it is
    /// given, indexed events are counted as not indexed (the log has them).
    pub fn attach_sink(&self, sink: Arc<dyn oss_ext::doc_sink::DocSink>) {
        if let Some((_, slot, _)) = &self.index {
            let _ = slot.set(sink);
        }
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
        self.queue.is_some() && self.allows(category, None)
    }

    /// Whether an event of `category` for `user` is recorded: what the stored
    /// audit configuration says when one is stored, else the node's settings.
    fn allows(&self, category: Category, user: Option<&str>) -> bool {
        if let Some((state, _)) = &self.stored
            && let Ok(config) = state.config()
            && let Some(stored) = config.audit()
        {
            return stored.records(category.name(), user);
        }
        self.settings.enabled(category)
    }

    /// Whether this node keeps its audit configuration in the object store.
    #[must_use]
    pub fn is_stored(&self) -> bool {
        self.stored.is_some()
    }

    /// Records that the audit configuration was changed by `user`. Always
    /// written to the log, whatever the new configuration says, so a change
    /// that switches auditing off is itself on record.
    pub fn record_config_change(&self, user: &str) {
        let Some(queue) = &self.queue else {
            return;
        };
        // ALLOC: one line, once a configuration change.
        let mut line =
            String::from("{\"audit_category\":\"AUDIT_CONFIG_CHANGED\",\"audit_timestamp\":");
        line.push_str(&(self.clock)().to_string());
        line.push_str(",\"audit_request_effective_user\":");
        quoted(&mut line, user);
        line.push_str("}\n");
        if !self.put(queue, (false, line)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many lines may wait for the log: the register's setting when the node follows it,
    /// else the start's.
    fn limit(&self) -> usize {
        self.stored
            .as_ref()
            .and_then(|(_, rt)| rt.current().audit_queue)
            .unwrap_or(self.settings.queue)
    }

    /// Puts `item` on the log queue unless `limit` lines already wait.
    fn put(&self, queue: &SyncSender<Line>, item: Line) -> bool {
        if self.pending.fetch_add(1, Ordering::Relaxed) >= self.limit() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        if queue.try_send(item).is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// `GET audit` on a node with stored configuration: the stored (or
    /// default) configuration in the plugin's shape, and this node's counters.
    #[must_use]
    pub fn describe_stored(&self, config: &str) -> String {
        let counts = self.index.as_ref().map_or_else(
            || "{}".to_owned(),
            |(_, _, c)| {
                format!(
                    "{{\"indexed\":{},\"dropped_window_cap\":{},\"dropped_sink_failed\":{},\"not_indexed\":{}}}",
                    c.indexed.load(Ordering::Relaxed),
                    c.dropped_window_cap.load(Ordering::Relaxed),
                    c.dropped_sink_failed.load(Ordering::Relaxed),
                    c.not_indexed.load(Ordering::Relaxed),
                )
            },
        );
        let body = config.strip_suffix('}').unwrap_or(config);
        // ALLOC: one answer a request.
        format!(
            "{body},\"stats\":{{\"dropped\":{},\"written\":{},\"index\":{counts},\"webhook\":{{\"posted\":{},\"failed\":{}}}}}}}",
            self.dropped.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
            self.hook
                .as_ref()
                .map_or(0, |(_, c)| c.posted.load(Ordering::Relaxed)),
            self.hook
                .as_ref()
                .map_or(0, |(_, c)| c.failed.load(Ordering::Relaxed)),
        )
    }

    /// Records `event` when its category is enabled; drops and counts it
    /// when the queue is full.
    pub fn record(&self, event: &Event<'_>) {
        let Some(queue) = &self.queue else {
            return;
        };
        if !self.allows(event.category, event.user) {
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
        if let Some(remote) = event.remote {
            // At most 39 bytes, written into the line already reserved.
            let _ = std::fmt::Write::write_fmt(
                &mut line,
                format_args!(",\"audit_request_remote_address\":\"{remote}\""),
            );
        }
        if let Some(status) = event.status {
            line.push_str(",\"audit_request_status\":");
            line.push_str(&status.to_string());
        }
        line.push_str("}\n");
        self.send(queue, event.category.name(), line, false);
    }

    /// Sends `line` of `category` to the sinks that are on and to the log,
    /// counting what a full queue drops. A compliance line goes to the log
    /// only while compliance lines fill less than half of its queue.
    fn send(
        &self,
        queue: &SyncSender<Line>,
        category: &'static str,
        line: String,
        compliance: bool,
    ) {
        if let Some((tx, _, _)) = &self.index
            && self.stored.as_ref().is_some_and(|(_, rt)| rt.current().audit_index)
            // ALLOC: one more copy of the line while an index sink is on.
            && tx.try_send((category, line.clone())).is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        if let Some((tx, _)) = &self.hook
            && self.stored.as_ref().is_some_and(|(_, rt)| rt.current().audit_webhook.is_some())
            // ALLOC: one more copy of the line while a webhook is on.
            && tx.try_send((category, line.clone())).is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        if compliance && self.compliance_queued.fetch_add(1, Ordering::Relaxed) >= self.limit() / 2
        {
            self.compliance_queued.fetch_sub(1, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !self.put(queue, (compliance, line)) {
            if compliance {
                self.compliance_queued.fetch_sub(1, Ordering::Relaxed);
            }
            self.dropped.fetch_add(1, Ordering::Relaxed);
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
            self.queue.is_some() && !names.is_empty(),
            names.join(","),
            self.limit(),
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
pub fn wall_millis() -> u64 {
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
