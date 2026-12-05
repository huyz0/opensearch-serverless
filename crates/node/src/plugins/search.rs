//! The `search` host operation over the node's own search: a plugin names an
//! index expression and a body and gets the response a `_search` would give.
//!
//! The search is the one the node's SQL endpoint and asynchronous search run,
//! so it takes the reader path and its refusals; the plugin supplies data,
//! never code. It runs as the caller: the indexes it names are judged against
//! the permissions of the call's principal, as a SQL statement's are, before
//! any search.

use std::sync::Arc;

use oss_ext::host::{HostError, Who};
use oss_ext::search::SearchSink;
use serde_json::Value;

use crate::sql_route::{SqlBackend, SqlFailure, SqlGuard};

/// The permission a plugin's search needs on each index it names.
const ACTION: &str = "indices:data/read/search";

/// Runs the searches plugins ask for on the node's reader.
pub struct NodeSearch {
    backend: Arc<dyn SqlBackend>,
    guard: Arc<dyn SqlGuard>,
}

impl NodeSearch {
    /// A sink searching through `backend`, the node's search, for callers
    /// `guard` allows.
    #[must_use]
    pub fn new(backend: Arc<dyn SqlBackend>, guard: Arc<dyn SqlGuard>) -> Self {
        Self { backend, guard }
    }
}

/// What a failed search is to the plugin: its own mistake below 500, the
/// node's trouble from there up.
fn refused(status: u16) -> HostError {
    if status < 500 {
        HostError::Invalid
    } else {
        HostError::Failed
    }
}

impl SearchSink for NodeSearch {
    fn search(&self, who: &Who<'_>, index: &str, body: &[u8]) -> Result<Vec<u8>, HostError> {
        // A body that is not a JSON object is a match-all, as for a job.
        let body: Value = serde_json::from_slice(body)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        // ALLOC: one name per index of the expression, at most its 1,024 bytes.
        let names: Vec<String> = if index.is_empty() {
            vec!["*".to_owned()]
        } else {
            index.split(',').map(str::to_owned).collect()
        };
        // The call carries its principal's name only, so it is judged as the
        // stored user of that name; a call with no principal as no one.
        // SDK Who::tenant is that attribution name, not a REST selector.
        // SearchSink receives no requested-tenant metadata to pass onward.
        let principal =
            (!who.tenant.is_empty()).then(|| oss_rest::Identity::stored(who.tenant.into()));
        let judged: Vec<&str> = names.iter().map(String::as_str).collect(); // ALLOC: as `names`.
        self.guard
            .allow(
                principal.as_deref(),
                oss_rest::RequestedTenant::Absent,
                ACTION,
                &judged,
            )
            .map_err(|_| HostError::Denied)?;
        self.backend.search(&names, &body).map_err(|e| match e {
            SqlFailure::Body(status, _) => refused(status),
            SqlFailure::Rest(e) => refused(e.status()),
        })
    }
}
