//! The node's running searches among its tasks: listed beside the by-query
//! tasks, read by id and cancelled by id, selector or action
//! (`docs/specs/search-tasks`). The searches live in the table that tracks
//! them; the registry only asks it.

use std::fmt::Write as _;
use std::sync::Arc;

use oss_doc::mapping::json::write_str;
use oss_rest::RestError;

use super::{Tasks, matches_actions, not_found, truncate};
use crate::search_task::{SearchTask, SearchTasks};

/// The most running searches one listing names, oldest first.
const LISTED_MAX: usize = 1_000;

impl Tasks {
    /// Lets the registry list and cancel the searches of `table`, once.
    pub fn set_searches(&self, table: Arc<dyn SearchTasks>) {
        self.searches.set(table).ok();
    }

    /// The running searches `viewer` may see whose action `actions` selects.
    pub(super) fn search_rows(
        &self,
        actions: Option<&str>,
        viewer: Option<&str>,
    ) -> Vec<SearchTask> {
        let Some(table) = self.searches.get() else {
            return Vec::new();
        };
        let mut rows = table.running(viewer);
        rows.retain(|t| matches_actions(actions, t.action));
        rows.sort_by_key(|t| t.number);
        rows.truncate(LISTED_MAX);
        rows
    }

    /// The running searches `viewer` owns.
    pub(super) fn search_owned(&self, viewer: Option<&str>) -> Vec<SearchTask> {
        self.searches
            .get()
            .map(|table| {
                let mut rows = table.running(viewer);
                // A search is owned by whoever may see it, unless it has no owner at all.
                rows.retain(|_| viewer.is_some());
                rows
            })
            .unwrap_or_default()
    }

    /// Cancels the searches `numbers` that `viewer` owns.
    pub(super) fn search_cancel(&self, numbers: &[u64], viewer: Option<&str>, now: u64) {
        if let (Some(table), false) = (self.searches.get(), numbers.is_empty()) {
            table.cancel(numbers, viewer, now);
        }
    }

    /// Whether a search of `numbers` is still running.
    pub(super) fn search_running(&self, numbers: &[u64]) -> bool {
        self.searches
            .get()
            .is_some_and(|table| table.any_running(numbers))
    }

    /// One search as a task shows it in a listing or a read.
    pub(super) fn search_json(&self, task: &SearchTask) -> String {
        // ALLOC: one task record, bounded by the cut description.
        let mut out = String::from(r#"{"node":"#);
        write_str(&mut out, &self.node);
        let _ = write!(
            out,
            r#","id":{},"type":"transport","action":"{}","description":"#,
            task.number, task.action
        );
        write_str(&mut out, &truncate(&task.description));
        let _ = write!(
            out,
            r#","start_time_in_millis":{},"running_time_in_nanos":{},"cancellable":true,"cancelled":{},"headers":{{"#,
            task.start_millis,
            task.running_nanos,
            task.cancelled_at.is_some()
        );
        if !task.opaque_id.is_empty() {
            out.push_str(r#""X-Opaque-Id":"#);
            write_str(&mut out, &task.opaque_id);
        }
        out.push_str("}}");
        out
    }

    /// One cancelled search as the cancel answer shows it.
    pub(super) fn search_cancel_info(&self, task: &SearchTask, now: u64) -> String {
        // ALLOC: one task record.
        let mut out = String::from(r#"{"node":"#);
        write_str(&mut out, &self.node);
        let _ = write!(
            out,
            r#","id":{},"type":"transport","action":"{}","start_time_in_millis":{},"running_time_in_nanos":{},"cancellable":true,"cancelled":true,"headers":{{}},"cancellation_time_millis":{}}}"#,
            task.number,
            task.action,
            task.start_millis,
            task.running_nanos,
            task.cancelled_at.unwrap_or(now)
        );
        out
    }

    /// `GET /_tasks/{id}` of a running search: not completed.
    pub(super) fn search_get(&self, id: u64, viewer: Option<&str>) -> Option<String> {
        let task = self.searches.get()?.find(id, viewer)?;
        Some(format!(
            r#"{{"completed":false,"task":{}}}"#,
            self.search_json(&task)
        ))
    }

    /// `POST /_tasks/{id}/_cancel` of a running search the viewer owns.
    pub(super) fn search_cancel_one(
        &self,
        id: u64,
        viewer: Option<&str>,
        now: u64,
    ) -> Result<String, RestError> {
        let task = self
            .search_owned(viewer)
            .into_iter()
            .find(|t| t.number == id)
            .ok_or_else(|| not_found(format!("task [{}:{id}] isn't running", self.node)))?;
        self.search_cancel(&[id], viewer, now);
        let mut out = String::from(r#"{"nodes":{"#);
        write_str(&mut out, &self.node);
        out.push_str(":{");
        out.push_str(&self.node_fields());
        let _ = write!(
            out,
            r#","tasks":{{"{}:{id}":{}}}}}}}}}"#,
            self.node,
            self.search_cancel_info(&task, now)
        );
        Ok(out)
    }
}
