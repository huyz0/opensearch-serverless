//! Small helpers of the task registry: action filters, the 404 and the bound on a kept answer.

use oss_rest::{Exception, RestError};

use oss_doc::mapping::json::write_str;

use super::{Entry, RESPONSE_MAX, TEXT_MAX, Tasks};
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

pub(super) fn matches_actions(filter: Option<&str>, action: &str) -> bool {
    filter.is_none_or(|list| {
        list.split(',')
            .any(|pattern| crate::by_query::node_selectors::simple_match(pattern, action))
    })
}

pub(super) fn not_found(reason: String) -> RestError {
    RestError::exception(404, Exception::new("resource_not_found_exception", reason))
}

pub(super) fn rejected(reason: &str) -> RestError {
    RestError::exception(
        429,
        Exception::new("es_rejected_execution_exception", reason.to_owned()), // ALLOC: error path.
    )
}

pub(super) fn truncate(text: &str) -> String {
    let mut end = text.len().min(TEXT_MAX);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text[..end].to_owned() // ALLOC: at most TEXT_MAX bytes.
}

/// `body` when it fits an entry, else with its failures dropped.
pub(super) fn fit_response(body: String) -> String {
    if body.len() <= RESPONSE_MAX {
        return body;
    }
    match body.find(r#""failures":["#) {
        Some(at) => {
            let mut cut = body;
            cut.truncate(at);
            cut.push_str(r#""failures":[]}"#);
            cut
        }
        None => String::from("{}"),
    }
}

impl Tasks {
    /// The fields that describe this node in a listing: its lease's name,
    /// address, host, ip, roles and attributes, or just its id as the name
    /// when no lease is held (a node alone).
    pub(super) fn node_fields(&self) -> String {
        if let Some(fields) = self
            .forwarder()
            .and_then(|forward| forward.describe(self.node()))
        {
            return fields;
        }
        // ALLOC: one short fragment a listing.
        let mut out = String::from(r#""name":"#);
        write_str(&mut out, self.node());
        out
    }
}

impl Tasks {
    pub(super) fn task_json(&self, entry: &Entry, now: u64, status: bool) -> String {
        let end = if entry.outcome.is_some() {
            entry.end
        } else {
            now
        };
        let nanos = end.saturating_sub(entry.start).saturating_mul(1_000_000);
        let mut out = String::new();
        out.push_str(r#"{"node":"#);
        write_str(&mut out, &self.node);
        let _ = write!(
            out,
            r#","id":{},"type":"transport","action":"{}","description":"#,
            entry.id, entry.action
        );
        write_str(&mut out, &entry.description);
        let _ = write!(
            out,
            r#","start_time_in_millis":{},"running_time_in_nanos":{nanos},"cancellable":true,"cancelled":{},"headers":{{}}}}"#,
            entry.start,
            entry.cancel.load(Ordering::Relaxed)
        );
        if let (true, Some(progress)) = (status, &entry.progress) {
            out.pop();
            out.push_str(r#","status":"#);
            out.push_str(&progress.status_json(entry.cancel.load(Ordering::Relaxed)));
            out.push('}');
        }
        out
    }
}
