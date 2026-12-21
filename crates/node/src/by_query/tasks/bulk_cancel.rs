//! Cancel a matched set in this node's registry and retain its response.

use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use oss_doc::mapping::json::write_str;
use oss_mem::{Pool, Reservation};
use oss_rest::RestError;

use super::{Entry, Tasks, matches_actions, not_found, rejected};
use std::time::Duration;

use crate::by_query::tasks_wait::Wait;

/// The maximum encoded response of one node. The signed transport can
/// relay the same bound as a response to an ordinary task call.
pub(in crate::by_query) const CANCEL_REPLY_BYTES: usize = 1 << 17;

/// The most records of a cancel's reply that name a task, searches included;
/// the rest are cancelled and counted.
const SEARCH_RECORDS_MAX: usize = 256;

pub(in crate::by_query) struct CancelReceipt {
    pub(in crate::by_query) body: String,
    _held: Reservation,
    pub(in crate::by_query) ids: Vec<u64>,
}

impl Tasks {
    /// Cancels matching owned tasks and returns their original records
    /// and IDs. Waiting is a separate operation after dispatch to all nodes.
    pub(in crate::by_query) fn cancel_matching(
        &self,
        number: Option<i64>,
        actions: Option<&str>,
        viewer: Option<&str>,
        parent_filtered: bool,
        now: u64,
    ) -> Result<CancelReceipt, RestError> {
        // ALLOC: the reply, one scratch task and the bounded task id list.
        let held = self
            .budget
            .try_reserve(Pool::RequestBodies, CANCEL_REPLY_BYTES.saturating_mul(2))
            .map_err(|_| rejected("this node cannot hold a task cancellation response"))?;
        let (body, mut ids) = {
            let mut state = self.lock();
            let mut found = number.is_none();
            let mut searches = Vec::new();
            if let Some(number) = number {
                let entry = state.running.iter().find(|entry| {
                    u64::try_from(number).ok() == Some(entry.id) && owned_by(entry, viewer)
                });
                if let Some(entry) = entry {
                    found = true;
                    if parent_filtered || !matches_actions(actions, &entry.action) {
                        return Err(RestError::illegal_argument(format!(
                            "task [{}:{number}] doesn't support this operation",
                            self.node()
                        )));
                    }
                } else if let Some(task) = u64::try_from(number).ok().and_then(|n| {
                    self.search_owned(viewer)
                        .into_iter()
                        .find(|t| t.number == n)
                }) {
                    found = true;
                    if parent_filtered || !matches_actions(actions, task.action) {
                        return Err(RestError::illegal_argument(format!(
                            "task [{}:{number}] doesn't support this operation",
                            self.node()
                        )));
                    }
                }
            }
            if !found {
                // ALLOC: error path, one task ID.
                return Err(not_found(format!(
                    "task [{}:{}] is not found",
                    self.node(),
                    number.unwrap_or_default()
                )));
            }
            if !parent_filtered {
                searches = self
                    .search_owned(viewer)
                    .into_iter()
                    .filter(|t| {
                        number.is_none_or(|id| u64::try_from(id).ok() == Some(t.number))
                            && matches_actions(actions, t.action)
                    })
                    .collect(); // ALLOC: the searches cancelled, bounded by the live table.
            }
            let selected = |entry: &super::Entry| {
                !parent_filtered
                    && number.is_none_or(|id| u64::try_from(id).ok() == Some(entry.id))
                    && matches_actions(actions, &entry.action)
                    && owned_by(entry, viewer)
            };
            let by_query: Vec<(u64, String)> = state
                .running
                .iter()
                .filter(|entry| selected(entry))
                .map(|entry| (entry.id, task_info(self.node(), entry, now)))
                .collect(); // ALLOC: one record a by-query task, at most MAX_RUNNING.
            // Every matching search is cancelled; records are written only
            // while the reply has room, and the rest are counted.
            let mut omitted = 0usize;
            let mut infos = by_query;
            for t in &searches {
                if infos.len() >= SEARCH_RECORDS_MAX {
                    omitted = omitted.saturating_add(1);
                } else {
                    // ALLOC: one record a search, at most SEARCH_RECORDS_MAX.
                    infos.push((t.number, self.search_cancel_info(t, now)));
                }
            }
            let mut body = String::with_capacity(CANCEL_REPLY_BYTES);
            body.push_str(r#"{"nodes":{"#);
            let mut ids = Vec::new();
            if !infos.is_empty() {
                write_str(&mut body, self.node());
                body.push_str(":{");
                body.push_str(&self.node_fields());
                body.push_str(r#","tasks":{"#);
                for (id, task) in &infos {
                    // ALLOC: one escaped key, bounded by the held node ID
                    // and a local task number.
                    let mut key = String::new();
                    write_str(&mut key, self.node());
                    key.pop();
                    let _ = write!(key, ":{id}\"");
                    // A comma, colon and four closing braces are the
                    // longest remaining framing for this task.
                    let needed = body
                        .len()
                        .saturating_add(task.len())
                        .saturating_add(key.len())
                        .saturating_add(6);
                    if needed > CANCEL_REPLY_BYTES {
                        return Err(rejected("the matched tasks exceed the task response limit"));
                    }
                    if !ids.is_empty() {
                        body.push(',');
                    }
                    body.push_str(&key);
                    body.push(':');
                    body.push_str(task);
                    ids.push(*id);
                }
                body.push_str("}}");
            }
            body.push_str("}}");
            if omitted > 0 {
                body.pop();
                let _ = write!(body, r#","x_serverless_omitted_tasks":{omitted}}}"#);
            }
            for entry in state.running.iter_mut().filter(|entry| selected(entry)) {
                entry.cancelled_at.get_or_insert(now);
                entry.cancel.store(true, Ordering::Relaxed);
                if let Some(p) = &entry.progress {
                    p.pace.cancel();
                }
            }
            let numbers: Vec<u64> = searches.iter().map(|t| t.number).collect(); // ALLOC: one number a search cancelled.
            self.search_cancel(&numbers, viewer, now);
            // The searches left out of the reply are cancelled and waited for too.
            ids.extend(
                searches
                    .iter()
                    .skip(searches.len().saturating_sub(omitted))
                    .map(|t| t.number),
            );
            (body, ids)
        };
        ids.sort_unstable();
        Ok(CancelReceipt {
            body,
            ids,
            _held: held,
        })
    }

    /// Waits for the sorted IDs retained by this caller's cancellation.
    pub(in crate::by_query) fn wait_for_cancelled(
        &self,
        ids: &[u64],
        viewer: Option<&str>,
        timeout: Duration,
    ) -> Result<(), RestError> {
        if ids.is_empty() {
            return Ok(());
        }
        Wait::start(timeout)?.until("tasks", || {
            let state = self.lock();
            let running = state
                .running
                .iter()
                .any(|entry| owned_by(entry, viewer) && ids.binary_search(&entry.id).is_ok());
            drop(state);
            Ok((!running && !self.search_running(ids)).then_some(()))
        })
    }
}

fn owned_by(entry: &Entry, viewer: Option<&str>) -> bool {
    viewer.is_some() && entry.owner.as_deref() == viewer
}

/// Stock's cancellation uses the compact task info without description,
/// progress or resource statistics. The first cancellation time is kept
/// with the entry, so repeated requests report the same timestamp.
fn task_info(node: &str, entry: &super::Entry, now: u64) -> String {
    // ALLOC: the fixed task fields, one bounded node ID and action name.
    let mut out = String::from(r#"{"node":"#);
    write_str(&mut out, node);
    let _ = write!(out, r#","id":{},"type":"transport","action":"#, entry.id);
    write_str(&mut out, &entry.action);
    let running = now.saturating_sub(entry.start).saturating_mul(1_000_000);
    let started = entry.start;
    let cancelled = entry.cancelled_at.unwrap_or(now);
    let _ = write!(
        out,
        r#","start_time_in_millis":{started},"running_time_in_nanos":{running},"cancellable":true,"cancelled":true,"headers":{{}},"cancellation_time_millis":{cancelled}}}"#,
    );
    out
}

#[cfg(test)]
mod tests;
