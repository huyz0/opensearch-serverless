//! `_cluster/health`'s `serverless_warnings.slot_moves`
//! (`docs/specs/serverless-clusters` AC-41): what the open slot moves of
//! this cluster say needs an administrator, judged against this node's
//! map. Any node reads the open register when health is asked, at most
//! once a [`KEPT`] (one GET, 64 KiB at most); a node with no map reads
//! nothing, and no request is made between health calls.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_doc::mapping::json::write_str;

use super::ReplicationService;
use super::move_record::{Entry, MAX_OPEN, Step};
use super::retire_pass::{Ready, ready};
use crate::settings::clusters_live::Mapped;

/// How long a read of the open moves is shown before health reads again.
const KEPT: Duration = Duration::from_secs(300);
/// How long past its hold a flipped move may wait for its retire before
/// health calls it stuck.
const STUCK_GRACE_MS: u64 = 3_600_000;
/// How many open moves make health warn that the register fills.
const NEAR_FULL: usize = MAX_OPEN.saturating_sub(4);

/// What the last read showed.
#[derive(Default)]
struct Shown {
    at: Option<Instant>,
    /// A health call reads now; the others show what is kept.
    reading: bool,
    body: Option<String>,
    /// The moves found lagging at the last read: one warns once it lags at
    /// two reads in a row, so a flip its run records in a moment is not
    /// shown.
    lagging: BTreeSet<String>,
}

/// The slot moves' part of `serverless_warnings`.
pub(super) struct MoveWarnings {
    service: Arc<ReplicationService>,
    shown: Mutex<Shown>,
}

impl MoveWarnings {
    pub(super) fn new(service: Arc<ReplicationService>) -> Self {
        Self {
            service,
            shown: Mutex::default(),
        }
    }
}

impl crate::plugin_gates::HealthWarnings for MoveWarnings {
    fn warnings(&self) -> Option<String> {
        let mapped = match self.service.live.routing() {
            Some(Ok(mapped)) => mapped,
            _ => return None,
        };
        {
            let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
            let fresh = shown.at.is_some_and(|at| at.elapsed() < KEPT);
            if fresh || shown.reading {
                return shown.body.clone();
            }
            shown.reading = true;
        }
        // The flag comes down however the read ends, a panic included, so
        // a later call reads again.
        let reading = Reading(&self.shown);
        let read = self.service.read_open();
        drop(reading);
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.at = Some(Instant::now());
        match read {
            Ok((open, _)) => {
                let hold = self.service.live.retire_hold_ms();
                let (body, lagging) = judge(&mapped, &open, now_ms(), hold, &shown.lagging);
                shown.body = body;
                shown.lagging = lagging;
            }
            Err(e) => {
                oss_obs::warn!(
                    "the open slot moves could not be read for health",
                    why = &format!("{e:?}")
                );
            }
        }
        shown.body.clone()
    }
}

/// Brings the reading flag down when dropped.
struct Reading<'a>(&'a Mutex<Shown>);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reading = false;
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The warnings `open` gives under `mapped` at `now_ms` with a retire hold
/// of `hold_ms`, as `{"slot_moves":{...}}` (none when nothing warns), and
/// the moves lagging now; `lagged` are those lagging at the last read.
pub(super) fn judge(
    mapped: &Mapped,
    open: &[Entry],
    now_ms: u64,
    hold_ms: u64,
    lagged: &BTreeSet<String>,
) -> (Option<String>, BTreeSet<String>) {
    // ALLOC: at most MAX_OPEN ids of each kind, read from one register.
    let (mut left, mut sealed, mut stuck, mut lagging, mut shown_lagging) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        BTreeSet::new(),
        Vec::new(),
    );
    for entry in open.iter().filter(|e| e.source == mapped.this()) {
        let id = entry.id();
        if entry.kept() {
            left.push(entry);
        } else if entry.step == Step::Retiring && entry.retire.walked {
            sealed.push(entry);
        } else {
            match ready(
                mapped,
                entry,
                now_ms.saturating_sub(STUCK_GRACE_MS),
                hold_ms,
            ) {
                Ready::Now => stuck.push(id),
                Ready::Lagging => {
                    if lagged.contains(&id) {
                        shown_lagging.push(id.clone());
                    }
                    lagging.insert(id);
                }
                Ready::No | Ready::At(_) => {}
            }
        }
    }
    let near_full = open.len() >= NEAR_FULL;
    if left.is_empty()
        && sealed.is_empty()
        && stuck.is_empty()
        && shown_lagging.is_empty()
        && !near_full
    {
        return (None, lagging);
    }
    // ALLOC: one object, bounded by the register it is read from.
    let mut out = String::with_capacity(256);
    out.push_str("{\"slot_moves\":{\"open\":");
    let _ = write!(out, "{},\"max_open\":{MAX_OPEN}", open.len());
    out.push_str(",\"left\":[");
    for (i, entry) in left.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        write_str(&mut out, &entry.id());
        let _ = write!(out, ",\"left\":{},\"names\":[", entry.retire.left);
        for (j, name) in entry.retire.left_names.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            write_str(&mut out, name);
        }
        out.push_str("]}");
    }
    out.push_str("],\"sealed_left\":[");
    for (i, entry) in sealed.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        write_str(&mut out, &entry.id());
        let _ = write!(out, ",\"sealed_left\":{}}}", entry.retire.sealed_left);
    }
    for (key, ids) in [("stuck", &stuck), ("lagging", &shown_lagging)] {
        let _ = write!(out, "],\"{key}\":[");
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_str(&mut out, id);
        }
    }
    out.push_str("]}}");
    (Some(out), lagging)
}

#[cfg(test)]
#[path = "move_warnings_tests.rs"]
mod tests;
