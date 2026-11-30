//! The `search` host operation over the node's own search: a plugin names an
//! index expression and a body and gets the response a `_search` would give.
//!
//! The search is the one the node's SQL endpoint and asynchronous search run,
//! so it takes the reader path and its refusals; the plugin supplies data,
//! never code.

use std::sync::Arc;

use oss_ext::host::{HostError, Who};
use oss_ext::search::SearchSink;
use serde_json::Value;

use crate::sql_route::{SqlBackend, SqlFailure};

/// Runs the searches plugins ask for on the node's reader.
pub struct NodeSearch {
    backend: Arc<dyn SqlBackend>,
}

impl NodeSearch {
    /// A sink searching through `backend`, the node's search.
    #[must_use]
    pub fn new(backend: Arc<dyn SqlBackend>) -> Self {
        Self { backend }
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
    fn search(&self, _who: &Who<'_>, index: &str, body: &[u8]) -> Result<Vec<u8>, HostError> {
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
        self.backend.search(&names, &body).map_err(|e| match e {
            SqlFailure::Body(status, _) => refused(status),
            SqlFailure::Rest(e) => refused(e.status()),
        })
    }
}
