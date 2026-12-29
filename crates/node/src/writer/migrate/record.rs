//! A migration's record (ADR 0220 item 2): one register in the catalog,
//! `<base>migrations/<id>`, created once and moved on by compare-and-swap,
//! so two runners never both move one migration.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse, write_str};

/// The most bytes of a record.
pub const MAX_RECORD_BYTES: usize = 64 << 10;

/// Where a migration is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Copying the source's commits.
    Copying,
    /// Reading the source's tails until they converge, or waiting for its
    /// signal.
    CatchingUp,
    /// Cut over: the aliases name the target, the source is guarded.
    CutOver,
    /// Stopped by `_cancel` before the cutover.
    Cancelled,
    /// Stopped by a failure, named in the record.
    Failed,
}

impl Phase {
    /// The phase's name in the record.
    pub fn name(self) -> &'static str {
        match self {
            Phase::Copying => "copying",
            Phase::CatchingUp => "catching_up",
            Phase::CutOver => "cut_over",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [
            Phase::Copying,
            Phase::CatchingUp,
            Phase::CutOver,
            Phase::Cancelled,
            Phase::Failed,
        ]
        .into_iter()
        .find(|p| p.name() == name)
    }

    /// Whether the migration stopped here for good.
    pub fn is_final(self) -> bool {
        matches!(self, Phase::CutOver | Phase::Cancelled | Phase::Failed)
    }
}

/// One migration, as its record holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The id it was started under.
    pub id: String,
    /// The source index's name.
    pub source: String,
    /// The source index's uuid, fixed at the start.
    pub source_uuid: String,
    /// The target index's name.
    pub target: String,
    /// The subset query as given; none copies every document.
    pub query: Option<Json>,
    /// A signal name the run waits for before its fence; none waits for
    /// nothing.
    pub wait_for_signal: Option<String>,
    /// Where it is.
    pub phase: Phase,
    /// Why it failed, when it did.
    pub reason: Option<String>,
    /// Documents the copy handed to the subset rule.
    pub copied: u64,
    /// Tail records handed to the subset rule.
    pub tail: u64,
    /// When it started, in milliseconds since the epoch.
    pub started_millis: u64,
    /// The node the run runs on, written as the run begins: a resume asks
    /// whether that run still can.
    pub node: Option<String>,
    /// The ephemeral id of the run node's process, which its lease names:
    /// a run whose process no lease names any more is not running.
    pub ephemeral: Option<String>,
    /// The run's generation in its target's seal, written as the run
    /// begins: a resume refuses a run its target sealed (it passed its
    /// cutover) or a later run replaced.
    pub seal: Option<u64>,
    /// A `_cancel` arrived, on any node: the run stops at its next read of
    /// the record, or one with no live run is moved to `cancelled`.
    pub cancel_requested: bool,
    /// The signals that arrived, on any node, oldest first.
    pub signals: Vec<String>,
    /// The runs resumed on their own after a failure, since a start or a
    /// resume asked for.
    pub attempts: u32,
    /// On a `failed` record whose failure may pass: the earliest time, in
    /// epoch milliseconds, the run is resumed on its own.
    pub retry_at_millis: Option<u64>,
    /// The run waits in its node's queue for a free slot: it has copied
    /// nothing and moved no seal yet. A record an older build rewrote drops
    /// the mark, so the node that queued it goes by the record naming it,
    /// not by the mark alone.
    pub queued: bool,
}

impl Record {
    /// The record as JSON.
    pub fn to_json(&self) -> String {
        // ALLOC: one record's text, bounded by MAX_RECORD_BYTES.
        let mut out = String::with_capacity(256);
        out.push_str("{\"id\":");
        write_str(&mut out, &self.id);
        out.push_str(",\"source\":");
        write_str(&mut out, &self.source);
        out.push_str(",\"source_uuid\":");
        write_str(&mut out, &self.source_uuid);
        out.push_str(",\"target\":");
        write_str(&mut out, &self.target);
        if let Some(query) = &self.query {
            out.push_str(",\"query\":");
            out.push_str(&query.to_json());
        }
        if let Some(signal) = &self.wait_for_signal {
            out.push_str(",\"wait_for_signal\":");
            write_str(&mut out, signal);
        }
        out.push_str(",\"phase\":");
        write_str(&mut out, self.phase.name());
        if let Some(reason) = &self.reason {
            out.push_str(",\"reason\":");
            write_str(&mut out, reason);
        }
        if let Some(node) = &self.node {
            out.push_str(",\"node\":");
            write_str(&mut out, node);
        }
        if let Some(ephemeral) = &self.ephemeral {
            out.push_str(",\"node_ephemeral_id\":");
            write_str(&mut out, ephemeral);
        }
        if let Some(seal) = self.seal {
            out.push_str(&format!(",\"seal_generation\":{seal}"));
        }
        if self.cancel_requested {
            out.push_str(",\"cancel_requested\":true");
        }
        if !self.signals.is_empty() {
            out.push_str(",\"signals\":[");
            for (n, signal) in self.signals.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                write_str(&mut out, signal);
            }
            out.push(']');
        }
        if self.attempts > 0 {
            out.push_str(&format!(",\"attempts\":{}", self.attempts));
        }
        if let Some(at) = self.retry_at_millis {
            out.push_str(&format!(",\"retry_at_millis\":{at}"));
        }
        if self.queued {
            out.push_str(",\"queued\":true");
        }
        out.push_str(&format!(
            ",\"copied\":{},\"tail\":{},\"started_millis\":{}}}",
            self.copied, self.tail, self.started_millis
        ));
        out
    }

    /// The record `text` holds.
    ///
    /// # Errors
    ///
    /// Text that is not a record.
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        let doc =
            parse(text).map_err(|e| format!("a migration record is not JSON: {}", e.reason))?;
        let text_of = |key: &str| match doc.get(key) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let need = |key: &str| {
            // ALLOC: error path; one message.
            text_of(key).ok_or_else(|| format!("a migration record has no [{key}]"))
        };
        let number = |key: &str| match doc.get(key) {
            Some(Json::Num(n)) => n.parse::<u64>().ok(),
            _ => None,
        };
        let phase = need("phase")?;
        Ok(Self {
            id: need("id")?,
            source: need("source")?,
            source_uuid: need("source_uuid")?,
            target: need("target")?,
            query: doc.get("query").cloned(),
            wait_for_signal: text_of("wait_for_signal"),
            phase: Phase::of(&phase)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a migration record has an unknown phase [{phase}]"))?,
            reason: text_of("reason"),
            copied: number("copied").unwrap_or(0),
            tail: number("tail").unwrap_or(0),
            started_millis: number("started_millis").unwrap_or(0),
            node: text_of("node"),
            ephemeral: text_of("node_ephemeral_id"),
            seal: number("seal_generation"),
            cancel_requested: matches!(doc.get("cancel_requested"), Some(Json::Bool(true))),
            signals: match doc.get("signals") {
                Some(Json::Arr(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        // ALLOC: one name a signal, bounded by MAX_RECORD_BYTES.
                        Json::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect(),
                // ALLOC: empty, allocates nothing.
                _ => Vec::new(),
            },
            attempts: number("attempts")
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            retry_at_millis: number("retry_at_millis"),
            queued: matches!(doc.get("queued"), Some(Json::Bool(true))),
        })
    }
}

/// The register of migration `id` under `base`.
pub fn key(base: &str, id: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}migrations/{id}")
}

/// Creates the record of a new migration: one conditional create. `false`
/// when one with its id exists.
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn create(store: &dyn BlobStore, base: &str, record: &Record) -> Result<Option<u64>, String> {
    let text = record.to_json();
    if text.len() > MAX_RECORD_BYTES {
        return Err("the migration record is too large".to_owned());
    }
    match store
        .create_register(&key(base, &record.id), text.as_bytes())
        .map_err(|e| e.to_string())?
    {
        SwapOutcome::Applied(generation) => Ok(Some(generation)),
        SwapOutcome::Conflict(_) => Ok(None),
    }
}

/// The record of migration `id` and its generation, or none: one GET.
///
/// # Errors
///
/// The store failing, or a register that is not a record.
pub fn read(store: &dyn BlobStore, base: &str, id: &str) -> Result<Option<(Record, u64)>, String> {
    // ALLOC: one buffer a read, MAX_RECORD_BYTES.
    let mut buf = vec![0u8; MAX_RECORD_BYTES];
    let Some(read) = store
        .read_register(&key(base, id), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let text = buf.get(..read.len).unwrap_or_default();
    Ok(Some((Record::parse(text)?, read.generation)))
}

/// Moves the record from `generation` to `record`: one conditional PUT. The
/// new generation, or none when another write moved it first.
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn swap(
    store: &dyn BlobStore,
    base: &str,
    generation: u64,
    record: &Record,
) -> Result<Option<u64>, String> {
    let text = record.to_json();
    if text.len() > MAX_RECORD_BYTES {
        return Err("the migration record is too large".to_owned());
    }
    match store
        .swap_register(&key(base, &record.id), generation, text.as_bytes())
        .map_err(|e| e.to_string())?
    {
        SwapOutcome::Applied(next) => Ok(Some(next)),
        SwapOutcome::Conflict(_) => Ok(None),
    }
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
